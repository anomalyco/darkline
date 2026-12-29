//! Engine tools in the UI: Reverse pages, Select odd/even pages, Create PDF from images, Split PDF
//! and Merge PDFs. All state lives in one `State` (split, merge, and the last done/failed hint).

use crate::app::App;
use crate::chrome::{self, Countdown};
use crate::tab::Tab;
use reader_i18n::t;
use reader_ops::Bytes;
use reader_ops::edit::split_merge::{
    MergeSource, SplitMode, SplitPart, build_split_part_bytes, merge_sources_to_bytes, plan_split,
};
use reader_ops::edit::{self, EditDoc, ImageInput, PageSize, Pick, SaveMode, SaveOptions};
use rune::time::Instant;
use rune::{
    Color, El, FileDialogOptions, Icon, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, Field, IconButton, IconButtonVariant, Kit,
    SegmentedControl, TextInput,
};
use rune_theme_opencode::icons as ic;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long a done hint pill stays before its countdown drains it.
const DONE_LIFE: Duration = Duration::from_secs(4);
const DIALOG_W: f32 = 480.0;
const PREVIEW_ROWS: usize = 5;
const PREVIEW_ROW_H: f32 = 28.0;
const MERGE_LIST_H: f32 = 260.0;

static MOVE_DOWN: Icon = Icon {
    name: "arrow-down",
    view: 16.0,
    body: r#"<g transform="rotate(180 8 8)"><path d="M8 12.5V3.5M11.5 7L8 3.5L4.5 7" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/></g>"#,
};

#[derive(Clone, Debug)]
pub struct MergeItem {
    pub name: String,
    pub path: Option<PathBuf>,
    pub is_current: bool,
    pub pages: usize,
}

#[derive(Default)]
pub struct MergeState {
    pub open: bool,
    pub items: Vec<MergeItem>,
    pub focused: usize,
    pub error: Option<String>,
    pub running: Option<MergeRunning>,
}

pub struct MergeRunning {
    rx: Receiver<Result<(Vec<u8>, usize), String>>,
    id: u64,
}

struct SplitRunning {
    rx: Receiver<Result<SplitOutcome, String>>,
    id: u64,
    writing: bool,
}

enum SplitOutcome {
    Folder { folder: PathBuf, count: usize },
    Zip { bytes: Vec<u8>, count: usize },
}

struct PendingSplit {
    doc: EditDoc,
    parts: Vec<SplitPart>,
    stem: String,
}

pub struct SplitState {
    pub open: bool,
    mode: usize,
    every: TextEdit,
    at: TextEdit,
    outline_starts: Vec<(usize, String)>,
    error: Option<String>,
    confirm_replace: Option<(PathBuf, usize)>,
    running: Option<SplitRunning>,
    pending: Option<PendingSplit>,
    web_target: Option<crate::files::Target>,
    pressed: bool,
}

impl SplitState {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let SplitState {
            open: _, mode: _, every, at,
            outline_starts: _, error: _, confirm_replace: _, running: _,
            pending: _, web_target: _, pressed: _,
        } = self;
        every.is_composing() || at.is_composing()
    }
}

impl Default for SplitState {
    fn default() -> Self {
        Self {
            open: false,
            mode: 0,
            every: TextEdit::new("1"),
            at: TextEdit::new(""),
            outline_starts: Vec::new(),
            error: None,
            confirm_replace: None,
            running: None,
            pending: None,
            web_target: None,
            pressed: false,
        }
    }
}

#[derive(Default)]
pub struct State {
    pub split: SplitState,
    pub merge: MergeState,
    pub done: Option<(String, Option<PathBuf>, Instant)>,
    pub failed: Option<String>,
}

impl State {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let State {
            split, merge: _, done: _, failed: _,
        } = self;
        split.composing()
    }
}

/// Any dialog field here holds an input method composition.
pub(super) fn composing() -> bool {
    with_state(|st| st.composing())
}

thread_local! {
    /// The one UI state for this thread. Kept out of `App` so this module can be added without
    /// changing `Edit`; the dialog's text fields point back into it through the lens functions below.
    static STATE: RefCell<Box<State>> = RefCell::new(Box::new(State::default()));
    /// The running countdown of the last done hint pill.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
    static NEXT_JOB: Cell<u64> = const { Cell::new(0) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        f(&mut guard)
    })
}

/// Split's or Merge's dialog is open.
pub fn is_open() -> bool {
    with_state(|st| st.split.open || st.merge.open)
}

/// The files in Merge's list, for the browser to keep (files/memory.rs).
#[cfg(not(feature = "fs"))]
pub fn listed() -> Vec<PathBuf> {
    with_state(|st| st.merge.items.iter().filter_map(|i| i.path.clone()).collect())
}

fn next_job() -> u64 {
    NEXT_JOB.with(|c| {
        let v = c.get() + 1;
        c.set(v);
        v
    })
}

/// The text-input lenses return a pointer into the heap-allocated state. The edit control only
/// calls them synchronously while handling input, never while `with_state` holds a borrow, so the
/// returned reference is valid for the duration of the call.
#[allow(unsafe_code)]
fn split_every_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.split.every as *mut TextEdit
    });
    unsafe { &mut *p }
}

#[allow(unsafe_code)]
fn split_at_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.split.at as *mut TextEdit
    });
    unsafe { &mut *p }
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        match (a.chars().next(), b.chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let ae = a.find(|c: char| !c.is_ascii_digit()).unwrap_or(a.len());
                    let be = b.find(|c: char| !c.is_ascii_digit()).unwrap_or(b.len());
                    let (na, nb) = (&a[..ae], &b[..be]);
                    let ta = na.trim_start_matches('0');
                    let tb = nb.trim_start_matches('0');
                    let ord = ta
                        .len()
                        .cmp(&tb.len())
                        .then_with(|| ta.cmp(tb))
                        .then_with(|| na.len().cmp(&nb.len()));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    a = &a[ae..];
                    b = &b[be..];
                } else {
                    let la = ca.to_ascii_lowercase();
                    let lb = cb.to_ascii_lowercase();
                    let ord = la.cmp(&lb);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    if ca != cb {
                        return ca.cmp(&cb);
                    }
                    a = &a[ca.len_utf8()..];
                    b = &b[cb.len_utf8()..];
                }
            }
        }
    }
}

fn split_stem(tab: &Tab) -> String {
    if tab.edit.untitled {
        return tab.title.clone();
    }
    tab.path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| tab.title.clone())
}

fn split_part_name(stem: &str, index: usize) -> String {
    format!("{stem} – {}.pdf", index + 1)
}

fn store_untitled(s: &App, tag: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    #[cfg(feature = "fs")]
    {
        let dir = s
            .dirs
            .as_ref()
            .map(|d| d.cache().to_path_buf())
            .unwrap_or_else(std::env::temp_dir)
            .join("untitled");
        reader_core::private::dir(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}-{tag}-{}.pdf", std::process::id(), s.next_id));
        reader_core::private::write(&path, bytes).map_err(|e| e.to_string())?;
        Ok(path)
    }
    #[cfg(not(feature = "fs"))]
    {
        let _ = (s, tag);
        Ok(crate::files::hold(
            &format!("{}.pdf", t::untitled()),
            bytes.to_vec(),
        ))
    }
}

fn open_untitled(s: &mut App, tag: &str, bytes: Vec<u8>) -> Result<(), String> {
    let path = store_untitled(s, tag, &bytes)?;
    let n = s.tabs.iter().filter(|t| t.edit.untitled).count();
    s.open_path(path);
    if let Some(tab) = s.tab_mut() {
        tab.edit.untitled = true;
        tab.title = if n == 0 {
            t::untitled().into()
        } else {
            t::untitled_n(n + 1)
        };
    }
    Ok(())
}

fn set_done(s: &mut App, words: String, folder: Option<PathBuf>) {
    let now = Instant::now();
    with_state(|st| {
        st.done = Some((words, folder, now));
        st.failed = None;
    });
    HINT.with(|h| *h.borrow_mut() = Some((now, Countdown::new(DONE_LIFE, now))));
    s.mark_dirty();
}

fn dismiss_done(s: &mut App) {
    with_state(|st| st.done = None);
    HINT.with(|h| *h.borrow_mut() = None);
    s.mark_dirty();
}

fn dismiss_failed(s: &mut App) {
    with_state(|st| st.failed = None);
    s.mark_dirty();
}

// ---- Reverse pages and Select odd / even ----

pub fn reverse_pages(s: &mut App) {
    let shown: Option<Vec<usize>> =
        super::page_commands::selected(s).map(|sel| sel.iter().copied().collect());
    let original: BTreeSet<usize> = s.tab().map(|t| t.edit.selected.clone()).unwrap_or_default();
    if s.tab().and_then(|t| t.doc.as_ref()).is_none() {
        return;
    }
    let Some(ed) = super::editor(s) else { return };
    let mut picks = ed.doc.picks();
    let n = picks.len();
    let selected_slots = match &shown {
        Some(sel) if sel.len() >= 2 => Some(sel.clone()),
        _ => None,
    };
    let slots: Vec<usize> = match &selected_slots {
        Some(sel) => sel.clone(),
        None if n >= 2 => (0..n).collect(),
        None => return,
    };
    let chosen: Vec<Pick> = slots
        .iter()
        .filter_map(|&i| picks.get(i).cloned())
        .collect();
    for (slot, page) in slots.iter().zip(chosen.iter().rev()) {
        picks[*slot] = *page;
    }
    let select: BTreeSet<usize> = match selected_slots {
        Some(sel) => sel.into_iter().collect(),
        None => original.into_iter().filter(|p| *p < n).collect(),
    };
    super::set_pages(s, picks, select);
}

pub fn select_parity(s: &mut App, odd: bool) {
    if !super::pages::open(s) && !crate::arrange::grid(s) {
        super::show_panel_transient(s, super::Panel::Pages);
    }
    let Some(n) = s.tab().and_then(|t| t.doc.as_ref().map(|d| d.page_count())) else {
        return;
    };
    let selected: BTreeSet<usize> = if odd {
        (0..n).step_by(2).collect()
    } else {
        (1..n).step_by(2).collect()
    };
    let anchor = selected.first().copied();
    if let Some(tab) = s.tab_mut() {
        tab.edit.selected = selected;
        tab.edit.anchor = anchor;
    }
    s.mark_dirty();
}

// ---- Create PDF from images ----

pub fn create_from_images(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::images_to_pdf_picker_title().into(),
        ..Default::default()
    }
    .filter(t::images_filter(), &super::picture::KINDS);
    crate::files::ask_open(tx, options, |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| from_images(s, paths));
}

/// A new PDF of the images chosen or dropped, a page each, by name.
pub fn from_images(s: &mut App, mut paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    paths.sort_by(|a, b| {
        natural_cmp(&file_name_of(a), &file_name_of(b)).then_with(|| a.cmp(b))
    });
    let mut images = Vec::with_capacity(paths.len());
    let mut failure = None;
    for path in &paths {
        let name = file_name_of(path);
        match crate::files::read(path) {
            Ok(bytes) => images.push(ImageInput { name, bytes }),
            Err(e) => {
                failure = Some(t::cant_read(name, e));
                break;
            }
        }
    }
    for path in &paths {
        crate::files::release(path);
    }
    if let Some(e) = failure {
        s.edit.error = Some(e);
        s.mark_dirty();
        return;
    }
    if images.is_empty() {
        return;
    }
    let count = images.len();
    let made = edit::images_to_pdf(&images, PageSize::Natural)
        .map_err(|e| e.to_string())
        .and_then(|doc| {
            doc.to_bytes(&SaveOptions::default())
                .map_err(|e| e.to_string())
        })
        .and_then(|bytes| open_untitled(s, "images", bytes));
    match made {
        Ok(()) => set_done(s, t::images_to_pdf_done(count as u64), None),
        Err(e) => {
            s.edit.error = Some(t::cant_make_from_images(e));
            s.mark_dirty();
        }
    }
}

// ---- Split PDF ----

fn parse_every(text: &str, max: usize) -> Result<usize, String> {
    let n = text
        .trim()
        .parse::<usize>()
        .map_err(|_| t::split_err_count(max as u64))?;
    if n == 0 || n > max {
        return Err(t::split_err_count(max as u64));
    }
    Ok(n)
}

fn parse_at(text: &str, max: usize) -> Result<Vec<usize>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(t::split_err_pages(max as u64));
    }
    let mut starts = Vec::new();
    for token in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
    {
        let page = token
            .parse::<usize>()
            .map_err(|_| t::split_err_pages(max as u64))?;
        if !(2..=max).contains(&page) {
            return Err(t::split_err_pages(max as u64));
        }
        starts.push(page);
    }
    if starts.is_empty() {
        return Err(t::split_err_pages(max as u64));
    }
    Ok(starts)
}

fn plan_for(st: &SplitState, page_count: usize) -> Result<Vec<SplitPart>, String> {
    match st.mode {
        0 => {
            let n = parse_every(&st.every.text, page_count)?;
            plan_split(page_count, &SplitMode::Every(n), &[])
                .map_err(|_| t::split_err_count(page_count as u64))
        }
        1 => {
            let starts = parse_at(&st.at.text, page_count)?;
            plan_split(page_count, &SplitMode::At(starts), &[])
                .map_err(|_| t::split_err_pages(page_count as u64))
        }
        _ => {
            if st.outline_starts.is_empty() {
                return Err(t::split_err_bookmarks().to_string());
            }
            plan_split(page_count, &SplitMode::ByOutline, &st.outline_starts)
                .map_err(|_| t::split_err_bookmarks().to_string())
        }
    }
}

pub fn open_split(s: &mut App, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    if super::editor(s).is_none() {
        return;
    }
    let outline_starts: Vec<(usize, String)> = s
        .tab()
        .and_then(|t| t.doc.as_ref())
        .map(|doc| {
            doc.outline()
                .into_iter()
                .filter_map(|item| item.page.map(|p| (p, item.title)))
                .collect()
        })
        .unwrap_or_default();
    s.popup = None;
    with_state(|st| {
        let sp = &mut st.split;
        sp.open = true;
        sp.mode = 0;
        sp.every = TextEdit::new("1");
        sp.at = TextEdit::new("");
        sp.outline_starts = outline_starts;
        sp.error = None;
        sp.confirm_replace = None;
        sp.running = None;
        sp.pending = None;
        sp.web_target = None;
        sp.pressed = false;
        st.done = None;
        st.failed = None;
    });
    tx.focus_when_shown("split-every", false);
    s.mark_dirty();
}

fn close_split(s: &mut App) {
    if with_state(|st| st.split.running.is_some()) {
        return;
    }
    with_state(|st| {
        let sp = &mut st.split;
        sp.open = false;
        sp.mode = 0;
        sp.error = None;
        sp.confirm_replace = None;
        sp.pending = None;
        sp.web_target = None;
        sp.pressed = false;
    });
    s.mark_dirty();
}

fn cancel_split_replace(s: &mut App) {
    with_state(|st| {
        st.split.confirm_replace = None;
        st.split.pending = None;
    });
    s.mark_dirty();
}

fn confirm_split_replace(s: &mut App) {
    let pending = with_state(|st| {
        let folder = st.split.confirm_replace.take().map(|(f, _)| f);
        st.split.pending.take().map(|p| (folder, p))
    });
    if let Some((Some(folder), pending)) = pending {
        start_split_job(
            s,
            pending.doc,
            pending.parts,
            pending.stem,
            Some(folder),
            None,
        );
    }
}

fn start_split_job(
    s: &mut App,
    doc: EditDoc,
    parts: Vec<SplitPart>,
    stem: String,
    folder: Option<PathBuf>,
    target: Option<crate::files::Target>,
) {
    let id = next_job();
    let (tx, rx) = channel();
    let worker_doc = doc;
    let worker_parts = parts;
    let worker_stem = stem;
    let worker_folder = folder;
    crate::background::spawn("split-pdf", move || {
        let result = (|| -> Result<SplitOutcome, String> {
            let mut entries = Vec::with_capacity(worker_parts.len());
            for part in &worker_parts {
                let bytes =
                    build_split_part_bytes(&worker_doc, &part.pages).map_err(|e| e.to_string())?;
                let name = split_part_name(&worker_stem, part.index);
                if let Some(dir) = &worker_folder {
                    crate::files::write_in_folder(dir, &name, &bytes)?;
                } else {
                    entries.push((name, bytes));
                }
            }
            if let Some(dir) = &worker_folder {
                Ok(SplitOutcome::Folder {
                    folder: dir.clone(),
                    count: worker_parts.len(),
                })
            } else {
                let bytes =
                    reader_export::images::bundle_zip(&entries).map_err(|e| e.to_string())?;
                Ok(SplitOutcome::Zip {
                    bytes,
                    count: entries.len(),
                })
            }
        })();
        let _ = tx.send(result);
        crate::boot::wake();
    })
    .expect("spawn split");
    with_state(|st| {
        let sp = &mut st.split;
        sp.running = Some(SplitRunning {
            rx,
            id,
            writing: false,
        });
        sp.web_target = target;
        sp.confirm_replace = None;
        sp.pending = None;
        sp.error = None;
        sp.pressed = false;
        sp.open = true;
        st.done = None;
        st.failed = None;
    });
    s.mark_dirty();
}

fn submit_split(s: &mut App, tx: &mut Tx) {
    if with_state(|st| st.split.running.is_some()) {
        return;
    }
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    let (page_count, stem, directory, doc, title_name) = {
        let Some(tab) = s.tab() else { return };
        let Some(ed) = tab.edit.editor.as_ref() else {
            return;
        };
        let page_count = ed.doc.page_count();
        let doc = ed.doc.clone();
        let stem = split_stem(tab);
        let directory = if tab.edit.untitled {
            None
        } else {
            tab.path.parent().map(Path::to_path_buf)
        };
        (page_count, stem, directory, doc, tab.title.clone())
    };
    let planned = with_state(|st| {
        st.split.pressed = true;
        plan_for(&st.split, page_count)
    });
    let parts = match planned {
        Ok(parts) if !parts.is_empty() => parts,
        Ok(_) => {
            with_state(|st| st.split.error = Some(t::split_err_bookmarks().to_string()));
            s.mark_dirty();
            return;
        }
        Err(e) => {
            with_state(|st| st.split.error = Some(e));
            s.mark_dirty();
            return;
        }
    };
    let names: Vec<String> = parts
        .iter()
        .map(|part| split_part_name(&stem, part.index))
        .collect();
    if crate::files::SUPPORTS_FOLDERS {
        let options = FileDialogOptions {
            title: t::split_folder_title().into(),
            directory,
            ..Default::default()
        };
        crate::files::ask_folder(tx, options, move |s, folder, _tx| {
            let existing = crate::files::existing_in_folder(&folder, &names);
            if existing > 0 {
                with_state(|st| {
                    st.split.confirm_replace = Some((folder.clone(), existing));
                    st.split.pending = Some(PendingSplit {
                        doc: doc.clone(),
                        parts: parts.clone(),
                        stem: stem.clone(),
                    });
                    st.split.error = None;
                });
                s.mark_dirty();
                return;
            }
            start_split_job(
                s,
                doc.clone(),
                parts.clone(),
                stem.clone(),
                Some(folder),
                None,
            );
        });
    } else {
        let file_name = format!("{stem} (split).zip");
        let options = FileDialogOptions {
            title: t::split_title(&title_name),
            file_name: Some(file_name),
            directory,
            ..Default::default()
        }
        .filter("ZIP", &["zip"]);
        crate::files::ask_save(tx, options, move |s, target, _tx| {
            start_split_job(
                s,
                doc.clone(),
                parts.clone(),
                stem.clone(),
                None,
                Some(target),
            );
        });
    }
}

// ---- Merge PDFs ----

fn merge_item_for_path(path: &Path) -> MergeItem {
    let name = file_name_of(path);
    let password = crate::edit::document::password(path);
    let pages = crate::files::open_document(path, password.as_deref())
        .map(|d| d.page_count())
        .unwrap_or(0);
    MergeItem {
        name,
        path: Some(path.to_path_buf()),
        is_current: false,
        pages,
    }
}

fn merge_current_item(s: &App) -> Option<MergeItem> {
    let tab = s.tab()?;
    tab.doc.as_ref()?;
    let pages = tab.edit.editor.as_ref().map_or_else(
        || tab.doc.as_ref().map_or(0, |d| d.page_count()),
        |e| e.doc.page_count(),
    );
    Some(MergeItem {
        name: tab.title.clone(),
        path: None,
        is_current: true,
        pages,
    })
}

pub fn open_merge(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::merge_picker_title().into(),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| merge_files(s, paths));
}

/// Merge PDFs' dialog on the files chosen or dropped, after the document in view.
pub fn merge_files(s: &mut App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let mut items = Vec::new();
    if let Some(current) = merge_current_item(s) {
        items.push(current);
    }
    for path in &paths {
        items.push(merge_item_for_path(path));
    }
    s.popup = None;
    with_state(|st| {
        st.merge.open = true;
        st.merge.items = items;
        st.merge.focused = 0;
        st.merge.error = None;
        st.merge.running = None;
        st.failed = None;
    });
    s.mark_dirty();
}

fn append_merge_files(s: &mut App, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let added: Vec<MergeItem> = paths.iter().map(|p| merge_item_for_path(p)).collect();
    let kept = with_state(|st| {
        if !st.merge.open {
            return false;
        }
        st.merge.items.extend(added);
        st.merge.error = None;
        true
    });
    if kept {
        s.mark_dirty();
    } else {
        for path in &paths {
            crate::files::release(path);
        }
    }
}

fn add_merge_files(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::merge_picker_title().into(),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_open(
        tx,
        options,
        |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| append_merge_files(s, paths),
    );
}

fn close_merge(s: &mut App) {
    let paths = with_state(|st| {
        let paths: Vec<PathBuf> = st
            .merge
            .items
            .iter()
            .filter(|i| !i.is_current)
            .filter_map(|i| i.path.clone())
            .collect();
        st.merge.open = false;
        st.merge.items.clear();
        st.merge.focused = 0;
        st.merge.error = None;
        st.merge.running = None;
        paths
    });
    for path in &paths {
        crate::files::release(path);
    }
    s.mark_dirty();
}

fn remove_merge_item(s: &mut App, i: usize) {
    let removed = with_state(|st| {
        if i >= st.merge.items.len() {
            return None;
        }
        let item = st.merge.items.remove(i);
        if st.merge.focused >= st.merge.items.len() {
            st.merge.focused = st.merge.items.len().saturating_sub(1);
        }
        st.merge.error = None;
        Some(item)
    });
    if let Some(item) = removed
        && !item.is_current
        && let Some(path) = &item.path
    {
        crate::files::release(path);
    }
    s.mark_dirty();
}

fn move_merge_item(s: &mut App, i: usize, delta: isize) -> bool {
    let moved = with_state(|st| {
        let len = st.merge.items.len();
        let to = match delta {
            d if d < 0 => i.checked_sub(1),
            d if d > 0 => (i + 1 < len).then_some(i + 1),
            _ => None,
        };
        let Some(to) = to else { return false };
        if i >= len {
            return false;
        }
        st.merge.items.swap(i, to);
        st.merge.focused = to;
        st.merge.error = None;
        true
    });
    if moved {
        s.mark_dirty();
    }
    moved
}

fn merge_failed(s: &mut App, why: String) {
    with_state(|st| {
        st.merge.running = None;
        st.merge.error = Some(why);
        st.failed = Some(t::merge_failed().to_string());
    });
    s.mark_dirty();
}

fn submit_merge(s: &mut App) {
    if with_state(|st| st.merge.running.is_some()) {
        return;
    }
    let items = with_state(|st| st.merge.items.clone());
    if items.len() < 2 {
        return;
    }
    let mut sources = Vec::with_capacity(items.len());
    for item in &items {
        if item.is_current {
            let Some(tab) = s.tab() else {
                merge_failed(s, t::merge_failed().to_string());
                return;
            };
            if tab.doc.is_none() {
                merge_failed(s, t::merge_failed().to_string());
                return;
            }
            let path = tab.path.clone();
            let password = crate::edit::document::password(&path);
            let dirty = tab.edit.dirty();
            let bytes = if dirty {
                let Some(ed) = super::editor(s) else {
                    let why = s
                        .edit
                        .error
                        .clone()
                        .unwrap_or_else(|| t::merge_failed().to_string());
                    merge_failed(s, why);
                    return;
                };
                let mut opts = SaveOptions {
                    mode: SaveMode::Rewrite,
                    ..Default::default()
                };
                if let Err(e) = crate::edit::document::keep_encrypted(&ed.doc, &path, &mut opts) {
                    merge_failed(s, e.to_string());
                    return;
                }
                match ed.doc.to_bytes(&opts) {
                    Ok(b) => Bytes::Owned(b),
                    Err(e) => {
                        merge_failed(s, e.to_string());
                        return;
                    }
                }
            } else {
                match crate::files::bytes(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        merge_failed(s, e.to_string());
                        return;
                    }
                }
            };
            sources.push(MergeSource {
                bytes: Arc::new(bytes),
                password,
                pages: None,
            });
        } else if let Some(path) = &item.path {
            let password = crate::edit::document::password(path);
            match crate::files::bytes(path) {
                Ok(bytes) => sources.push(MergeSource {
                    bytes: Arc::new(bytes),
                    password,
                    pages: None,
                }),
                Err(e) => {
                    merge_failed(s, e.to_string());
                    return;
                }
            }
        }
    }
    if sources.len() < 2 {
        merge_failed(s, t::merge_err_need_two().to_string());
        return;
    }
    let id = next_job();
    let (tx, rx) = channel();
    crate::background::spawn("merge-pdf", move || {
        let result = merge_sources_to_bytes(&sources).map_err(|e| e.to_string());
        let _ = tx.send(result);
        crate::boot::wake();
    })
    .expect("spawn merge");
    with_state(|st| {
        st.merge.running = Some(MergeRunning { rx, id });
        st.merge.error = None;
        st.failed = None;
    });
    s.mark_dirty();
}

// ---- Polling and hints ----

pub fn poll(s: &mut App) -> bool {
    let mut changed = false;

    // Split finished (worker result).
    let split_msg = with_state(|st| {
        let run = st.split.running.as_ref()?;
        if run.writing {
            return None;
        }
        run.rx.try_recv().ok().map(|res| (run.id, res))
    });
    if let Some((id, res)) = split_msg {
        match res {
            Ok(SplitOutcome::Folder { folder, count }) => {
                let applied = with_state(|st| {
                    let Some(run) = st.split.running.as_ref() else {
                        return false;
                    };
                    if run.id != id {
                        return false;
                    }
                    st.split.running = None;
                    st.split.open = false;
                    st.split.confirm_replace = None;
                    st.split.pending = None;
                    st.split.web_target = None;
                    st.split.error = None;
                    st.split.pressed = false;
                    true
                });
                if applied {
                    set_done(s, t::split_done(count as u64), Some(folder));
                    changed = true;
                }
            }
            Ok(SplitOutcome::Zip { bytes, count }) => {
                let target = with_state(|st| {
                    let run = st.split.running.as_mut()?;
                    if run.id != id {
                        return None;
                    }
                    run.writing = true;
                    st.split.web_target.take()
                });
                if let Some(target) = target {
                    crate::files::write_target(&target, bytes, move |s, result| {
                        let applied = with_state(|st| {
                            let Some(run) = st.split.running.as_ref() else {
                                return false;
                            };
                            if run.id != id || !run.writing {
                                return false;
                            }
                            st.split.running = None;
                            st.split.web_target = None;
                            match result {
                                Ok(()) => {
                                    st.split.open = false;
                                    st.split.confirm_replace = None;
                                    st.split.pending = None;
                                    st.split.error = None;
                                    st.split.pressed = false;
                                    true
                                }
                                Err(_) => {
                                    st.split.open = false;
                                    st.split.confirm_replace = None;
                                    st.split.pending = None;
                                    st.failed = Some(t::split_failed().to_string());
                                    false
                                }
                            }
                        });
                        if applied {
                            set_done(s, t::split_done(count as u64), None);
                        } else if with_state(|st| st.failed.is_some()) {
                            s.mark_dirty();
                        }
                    });
                } else {
                    with_state(|st| {
                        if st.split.running.as_ref().is_some_and(|r| r.id == id) {
                            st.split.running = None;
                            st.split.open = false;
                            st.failed = Some(t::split_failed().to_string());
                        }
                    });
                    s.mark_dirty();
                    changed = true;
                }
            }
            Err(_) => {
                let applied = with_state(|st| {
                    if st.split.running.as_ref().is_some_and(|r| r.id == id) {
                        st.split.running = None;
                        st.split.open = false;
                        st.split.confirm_replace = None;
                        st.split.pending = None;
                        st.split.web_target = None;
                        st.split.error = None;
                        st.split.pressed = false;
                        st.failed = Some(t::split_failed().to_string());
                        true
                    } else {
                        false
                    }
                });
                if applied {
                    s.mark_dirty();
                    changed = true;
                }
            }
        }
    }

    // Merge finished (worker result).
    let merge_msg = with_state(|st| {
        let run = st.merge.running.as_ref()?;
        let res = run.rx.try_recv().ok()?;
        Some((run.id, res))
    });
    if let Some((id, res)) = merge_msg {
        let still = with_state(|st| st.merge.running.as_ref().is_some_and(|r| r.id == id));
        if still {
            match res {
                Ok((bytes, _pages)) => match open_untitled(s, "merged", bytes) {
                    Ok(()) => {
                        let paths = with_state(|st| {
                            let paths: Vec<PathBuf> = st
                                .merge
                                .items
                                .iter()
                                .filter(|i| !i.is_current)
                                .filter_map(|i| i.path.clone())
                                .collect();
                            st.merge.running = None;
                            st.merge.open = false;
                            st.merge.items.clear();
                            st.merge.focused = 0;
                            st.merge.error = None;
                            st.failed = None;
                            paths
                        });
                        for path in &paths {
                            crate::files::release(path);
                        }
                        s.mark_dirty();
                        changed = true;
                    }
                    Err(e) => {
                        with_state(|st| {
                            st.merge.running = None;
                            st.merge.error = Some(e);
                            st.failed = Some(t::merge_failed().to_string());
                        });
                        s.mark_dirty();
                        changed = true;
                    }
                },
                Err(e) => {
                    with_state(|st| {
                        st.merge.running = None;
                        st.merge.error = Some(e);
                        st.failed = Some(t::merge_failed().to_string());
                    });
                    s.mark_dirty();
                    changed = true;
                }
            }
        }
    }

    // Done hint expiry.
    let now = Instant::now();
    let hint_expired = HINT.with(|h| {
        h.borrow()
            .as_ref()
            .and_then(|(_, c)| c.until)
            .is_some_and(|until| now >= until)
    });
    if hint_expired {
        HINT.with(|h| *h.borrow_mut() = None);
        let had = with_state(|st| st.done.take().is_some());
        if had {
            s.mark_dirty();
            changed = true;
        }
    }

    changed
}

/// The last done hint pill, neutral, with its countdown draining along its foot.
pub fn pill(_s: &App, k: &Kit) -> Option<El> {
    with_state(|st| -> Option<El> {
        let (words, folder, started) = st.done.as_ref()?;
        let words = words.clone();
        let folder = folder.clone();
        let started = *started;
        let c = &k.c;
        let line = HINT.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_none_or(|(at, _)| *at != started) {
                *h = Some((started, Countdown::new(DONE_LIFE, started)));
            }
            h.as_ref()
                .expect("hint timer just set")
                .1
                .line("split-done-time", 320.0, 14.0, k)
        });
        let mut p = row()
            .key("split-done")
            .role("status")
            .min_h(28.0)
            .pl(12.0)
            .pr(4.0)
            .gap(6.0)
            .radius(14.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .fill(c.bg_base)
            .child(
                text(words)
                    .font(k.ty.small_medium.features(chrome::TNUM))
                    .color(c.text_muted)
                    .wrap()
                    .shrink()
                    .min_w(0.0)
                    .py(5.0),
            );
        if crate::files::SUPPORTS_FOLDERS && folder.is_some() {
            p = p.child(
                Button::new(t::img_export_show_folder())
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|_s: &mut App| {
                        with_state(|st| {
                            if let Some((_, Some(dir), _)) = &st.done {
                                crate::files::open_folder_in_shell(dir);
                            }
                        });
                    })
                    .build(k)
                    .key("split-done-folder"),
            );
        }
        p = p
            .child(
                IconButton::new(&ic::XMARK_SMALL)
                    .variant(IconButtonVariant::GhostMuted)
                    .help(t::close())
                    .on_press(dismiss_done)
                    .build(k)
                    .key("split-done-close"),
            )
            .child(line)
            .on_hover_change(move |_s: &mut App, over: bool, tx: &mut Tx| {
                HINT.with(|h| {
                    let mut h = h.borrow_mut();
                    if h.as_ref().is_none_or(|(at, _)| *at != started) {
                        *h = Some((started, Countdown::new(DONE_LIFE, started)));
                    }
                    if let Some((_, timer)) = h.as_mut() {
                        timer.hover(over, tx);
                    }
                });
            });
        Some(
            row()
                .w_full()
                .px(16.0)
                .justify_center()
                .child(k.elevate(p, &k.elevation.floating)),
        )
    })
}

/// The last failure: an error pill with Close.
pub fn error_pill(_s: &App, k: &Kit) -> Option<El> {
    let title = with_state(|st| st.failed.clone())?;
    Some(chrome::error_pill(
        chrome::Failed {
            key: "split-merge-error",
            title,
            about: None,
            fix: None,
            details: None,
            close: dismiss_failed,
        },
        k,
    ))
}

// ---- Dialogs ----

fn split_layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let (open, confirm) = with_state(|st| (st.split.open, st.split.confirm_replace.clone()));
    if !open {
        return;
    }
    if let Some((folder, count)) = confirm {
        let title = t::split_replace_title(count as u64, folder.display());
        let actions = row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .justify_end()
            .child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .on_press(cancel_split_replace)
                    .build(k)
                    .key("split-replace-cancel"),
            )
            .child(
                Button::new(t::split_replace_btn())
                    .variant(ButtonVariant::Submit)
                    .shortcut("↩")
                    .on_press(confirm_split_replace)
                    .build(k)
                    .key("split-replace-ok"),
            );
        crate::chrome::dialog("split-replace", title, None, k)
            .width(DIALOG_W)
            .fit()
            .open(true)
            .on_close(cancel_split_replace)
            .child(actions)
            .build(k, layer);
        return;
    }

    let page_count = s
        .tab()
        .and_then(|t| t.edit.editor.as_ref().map(|e| e.doc.page_count()))
        .or_else(|| s.tab().and_then(|t| t.doc.as_ref().map(|d| d.page_count())))
        .unwrap_or(0);
    let title_name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let stem = s.tab().map(split_stem).unwrap_or_default();
    let dirty = s.tab().is_some_and(|t| t.edit.dirty());
    let c = &k.c;
    with_state(|st| {
        let sp = &st.split;
        let labels: Vec<String> = if sp.outline_starts.is_empty() {
            vec![
                t::split_mode_count().to_string(),
                t::split_mode_at().to_string(),
            ]
        } else {
            vec![
                t::split_mode_count().to_string(),
                t::split_mode_at().to_string(),
                t::split_mode_bookmarks().to_string(),
            ]
        };
        let picked = sp.mode.min(labels.len().saturating_sub(1));
        let mode_label = t::split_mode();
        let mode = SegmentedControl::new(&labels, Some(picked))
            .width(Some(DIALOG_W - 32.0))
            .label(mode_label)
            .on_pick(|s: &mut App, i: usize, tx: &mut Tx| {
                with_state(|st| {
                    let sp = &mut st.split;
                    sp.mode = i;
                    sp.error = None;
                    sp.pressed = false;
                });
                tx.focus_when_shown(if i == 0 { "split-every" } else { "split-at" }, false);
                s.mark_dirty();
            });
        let mut body = col().w_full().px(16.0).gap(12.0);
        body = body.child(
            Field::new()
                .label(mode_label)
                .control(mode.build(k).key("split-mode"))
                .build(k),
        );

        let preview = plan_for(sp, page_count);
        match sp.mode {
            0 => {
                let input = TextInput::new(&sp.every)
                    .label(t::split_pages_per_file())
                    .width(None)
                    .invalid(preview.is_err())
                    .on_edit(split_every_lens)
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        with_state(|st| st.split.error = None);
                        s.mark_dirty();
                    })
                    .on_submit(submit_split)
                    .build(k)
                    .key("split-every");
                body = body.child(
                    Field::new()
                        .label(t::split_pages_per_file())
                        .control(input)
                        .build(k),
                );
            }
            1 => {
                let input = TextInput::new(&sp.at)
                    .label(t::split_start_at())
                    .placeholder(t::split_start_at_placeholder())
                    .width(None)
                    .invalid(preview.is_err())
                    .on_edit(split_at_lens)
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        with_state(|st| st.split.error = None);
                        s.mark_dirty();
                    })
                    .on_submit(submit_split)
                    .build(k)
                    .key("split-at");
                body = body.child(
                    Field::new()
                        .label(t::split_start_at())
                        .control(input)
                        .build(k),
                );
            }
            _ => {}
        }
        if dirty {
            body = body.child(
                text(t::split_unsaved_note())
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .w_full()
                    .key("split-unsaved"),
            );
        }
        let active_nonempty = match sp.mode {
            0 => !sp.every.text.trim().is_empty(),
            1 => !sp.at.text.trim().is_empty(),
            _ => true,
        };
        let mut shown_error = sp.error.clone();
        if shown_error.is_none()
            && (sp.pressed || active_nonempty)
            && let Err(e) = &preview
        {
            shown_error = Some(e.clone());
        }
        if let Some(e) = shown_error {
            body = body.child(chrome::inline_error("split-error", e, k).w_full());
        }
        if let Ok(parts) = &preview
            && !parts.is_empty()
        {
            let mut list = col()
                .w_full()
                .gap(2.0)
                .max_h(
                    PREVIEW_ROWS as f32 * PREVIEW_ROW_H
                        + (PREVIEW_ROWS.saturating_sub(1)) as f32 * 2.0,
                )
                .scroll(ScrollSpec::default())
                .scroll_edge_fade(16.0);
            for part in parts {
                let first = part.pages.first().map_or(1, |p| p + 1);
                let last = part.pages.last().map_or(first, |p| p + 1);
                let range = if first == last {
                    t::fonts_page(first as u64)
                } else {
                    format!("{} {}–{}", t::pages(), first, last)
                };
                let file = split_part_name(&stem, part.index);
                list = list.child(
                    row()
                        .w_full()
                        .min_h(PREVIEW_ROW_H)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(file)
                                .font(k.ty.small)
                                .color(c.text_base)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(
                            text(range)
                                .font(k.ty.small.features(chrome::TNUM))
                                .color(c.text_muted)
                                .shrink(),
                        ),
                );
            }
            body = body.child(list.key("split-preview"));
        }
        let parts_len = preview.as_ref().map_or(0, Vec::len);
        let busy = sp.running.is_some();
        let primary = chrome::busy_button(
            &t::split_btn(parts_len as u64),
            busy,
            ButtonVariant::Submit,
            k,
        )
        .shortcut("↩")
        .on_press(submit_split)
        .build(k)
        .key("split-ok");
        let actions = row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .justify_end()
            .child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .on_press(close_split)
                    .build(k)
                    .key("split-cancel"),
            )
            .child(primary);
        crate::chrome::dialog("split", t::split_title(title_name), None, k)
            .width(DIALOG_W)
            .fit()
            .open(true)
            .on_close(close_split)
            .child(body)
            .child(actions)
            .build(k, layer);
    });
}

fn merge_layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let _ = s;
    with_state(|st| {
        if !st.merge.open {
            return;
        }
        let items = st.merge.items.clone();
        let focused = st.merge.focused;
        let busy = st.merge.running.is_some();
        let error = st.merge.error.clone();
        let c = &k.c;
        let total_pages: usize = items.iter().map(|i| i.pages).sum();
        let mut list = col()
            .w_full()
            .gap(2.0)
            .max_h(MERGE_LIST_H)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .role("list")
            .label(t::merge_title());
        for (i, item) in items.iter().enumerate() {
            let name = if item.is_current {
                t::merge_this_document(&item.name)
            } else {
                item.name.clone()
            };
            let up = IconButton::new(&ic::ARROW_UP)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help(t::markup_move_up())
                .disabled(i == 0)
                .on_press(move |s: &mut App| {
                    move_merge_item(s, i, -1);
                })
                .build(k)
                .key(format!("merge-up-{i}"));
            let down = IconButton::new(&MOVE_DOWN)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help(t::markup_move_down())
                .disabled(i + 1 >= items.len())
                .on_press(move |s: &mut App| {
                    move_merge_item(s, i, 1);
                })
                .build(k)
                .key(format!("merge-down-{i}"));
            let remove = IconButton::new(&ic::TRASH)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help(t::merge_remove_file())
                .on_press(move |s: &mut App| remove_merge_item(s, i))
                .build(k)
                .key(format!("merge-remove-{i}"));
            let row_el = row()
                .key(format!("merge-item-{i}"))
                .w_full()
                .min_h(32.0)
                .gap(4.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(if i == focused {
                    c.hover
                } else {
                    Color::TRANSPARENT
                })
                .child(up)
                .child(down)
                .child(
                    text(name)
                        .font(k.ty.ui)
                        .color(c.text_base)
                        .truncate_middle()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(t::merge_pages_count(item.pages as u64))
                        .font(k.ty.small.features(chrome::TNUM))
                        .color(c.text_faint)
                        .shrink(),
                )
                .child(remove);
            list = list.child(row_el);
        }
        let mut body = col().w_full().px(16.0).gap(12.0);
        body = body.child(list);
        body = body.child(
            text(t::merge_total(items.len() as u64, total_pages as u64))
                .font(k.ty.ui_medium.features(chrome::TNUM))
                .color(c.text_base)
                .wrap()
                .w_full(),
        );
        if items.len() < 2 {
            body = body.child(
                chrome::inline_error("merge-need-two", t::merge_err_need_two().to_string(), k)
                    .w_full(),
            );
        }
        if let Some(e) = error {
            body = body.child(chrome::inline_error("merge-error", e, k).w_full());
        }
        let primary = chrome::busy_button(
            &t::merge_btn(items.len() as u64),
            busy,
            ButtonVariant::Submit,
            k,
        )
        .shortcut("↩")
        .on_press(submit_merge)
        .build(k)
        .key("merge-ok");
        let actions = row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .child(
                Button::new(t::merge_add_files())
                    .variant(ButtonVariant::Outline)
                    .on_press(add_merge_files)
                    .build(k)
                    .key("merge-add"),
            )
            .child(row().grow(1.0))
            .child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .on_press(close_merge)
                    .build(k)
                    .key("merge-cancel"),
            )
            .child(primary);
        Dialog::new("merge", t::merge_title())
            .close_button(false)
            .width(DIALOG_W)
            .fit()
            .open(true)
            .on_close(close_merge)
            .on_key(|s: &mut App, ev: &KeyEvent, _tx: &mut Tx| {
                if !ev.mods.alt {
                    return false;
                }
                let focused = with_state(|st| st.merge.focused);
                match ev.key {
                    Key::Up => move_merge_item(s, focused, -1),
                    Key::Down => move_merge_item(s, focused, 1),
                    _ => false,
                }
            })
            .child(body)
            .child(actions)
            .build(k, layer);
    });
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    split_layers(s, k, layer);
    merge_layers(s, k, layer);
}
