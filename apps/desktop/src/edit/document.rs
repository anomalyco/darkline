//! Document-wide edits: Reduce File Size, Encrypt (on an encrypted file: Change Password and
//! Remove Password), Properties, and the password an encrypted file opens with. Each asks in a
//! rune-kit `Dialog`. A reduced copy is saved where the save sheet says; passwords rewrite the
//! file (always a rewrite, per the save policy); properties are an edit, undone with the others
//! and saved with ⌘S.

use reader_i18n::{Msg, msg, t};
use crate::app::App;
use reader_ops::edit::{self, EditDoc, EncryptOptions, Metadata, Op, SaveMode, SaveOptions};
use rune::{El, FileDialogOptions, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text};
use rune::time::Instant;
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Dialog, Field, IconButton, IconButtonVariant, Kit, ListRow, SegmentedControl, TextInput};
use rune_theme_opencode::icons as ic;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Reduce,
    /// Encrypt, or with a password already, Password (change it or remove it).
    Encrypt,
    Properties,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PropsTab {
    #[default]
    Info,
    Security,
    Fonts,
    Attachments,
    Pages,
}

impl PropsTab {
    /// Old name of the Pages tab (page geometry, colour spaces and annotations), kept for callers
    /// still asking for it by the boxes-only name.
    #[allow(non_upper_case_globals)]
    pub const PageBoxes: PropsTab = PropsTab::Pages;
    pub const PAGE_BOXES: PropsTab = PropsTab::Pages;

    fn from_index(i: usize) -> PropsTab {
        match i {
            0 => PropsTab::Info,
            1 => PropsTab::Security,
            2 => PropsTab::Fonts,
            3 => PropsTab::Attachments,
            _ => PropsTab::Pages,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Where the Pages tab opens scrolled to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropsSection {
    Top,
    Colour,
    Annotations,
    HiddenText,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Load {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

struct Hint {
    text: String,
    at: Instant,
}

/// How long a neutral document hint (metadata removed, attachment saved) stays.
const HINT_SHOWN: Duration = Duration::from_secs(5);

/// A reduced copy written beside the file, waiting for Save Copy.
pub struct Compressed {
    temp: PathBuf,
    pub reduced: edit::compress::Reduced,
    /// Target size's: the size it was made to fit under, and whether it does.
    pub fit: Option<(u64, bool)>,
}

/// Removed when dropped: cancelled, replaced, or the app quitting with the dialog open.
impl Drop for Compressed {
    fn drop(&mut self) {
        crate::files::remove(&self.temp);
    }
}

type StatsRx = Option<Receiver<(u64, Option<(usize, usize)>)>>;
type SizeRx = Option<Receiver<(u64, Result<Option<reader_ops::inspect::SizeBreakdown>, String>)>>;
type PropsRx = Option<Receiver<(u64, Option<reader_ops::inspect::ColorInventory>, Vec<reader_ops::inspect::AnnotTypeCount>)>>;
type HiddenRx = Option<Receiver<(u64, Result<(Vec<HiddenRow>, usize), String>)>>;

const MAX_HIDDEN_ROWS: usize = 200;

#[derive(Clone, Debug)]
struct HiddenRow {
    page: usize,
    reason: reader_core::HiddenBy,
    text: String,
}

#[derive(Default)]
pub struct State {
    pub open: Option<Which>,
    /// Reduce File Size: 0 lossless, 1 images to 150 dpi, 2 images to 72 dpi, 3 (`TARGET`) the
    /// finest copy under `target` bytes.
    pub level: usize,
    /// Reduce File Size: save the copy with Fast web view (linearized).
    pub linearize: bool,
    pub target: u64,
    /// Target size's field for a size other than the presets, and whether what's in it isn't one.
    pub other: TextEdit,
    other_bad: bool,
    /// Reduce File Size: the document is digitally signed, so the copy (a rewrite) has no
    /// signature. Counted once as the dialog opens: walking the form fields costs on a big form.
    signed: bool,
    job: u64,
    /// Stops the copy under way: another level picked, or the dialog closed.
    cancel: Option<reader_core::CancelToken>,
    rx: Option<Receiver<(u64, Result<Compressed, String>)>>,
    pub result: Option<Result<Compressed, String>>,
    pub pw: TextEdit,
    pub pw2: TextEdit,
    /// Properties: title, author, subject, keywords as typed, and as they were.
    pub fields: [TextEdit; 4],
    before: [String; 4],
    /// Info fields remembered while Remove all metadata is checked, to restore when unchecked.
    fields_backup: [String; 4],
    strip_metadata: bool,
    meta: Option<Metadata>,
    pub error: Option<String>,
    /// Properties: active tab and its cached inspector data, read once as the dialog opens (and
    /// refreshed after attachment edits). The inspector shares the preview document's parsed PDF.
    pub props_tab: PropsTab,
    /// Section key of the Pages tab to scroll into view once Properties is laid out and its
    /// initial workers (colour/annotations, hidden text) finish sizing the content.
    props_scroll: Option<&'static str>,
    /// Remaining polls to re-issue `scroll_key_to` after opening or after a worker updates the
    /// Pages tab's height, so the scroll lands against the laid-out dialog.
    props_scroll_frames: u8,
    inspector: Option<reader_ops::inspect::Inspector>,
    summary: Option<reader_ops::inspect::Summary>,
    security: Option<reader_ops::inspect::Security>,
    sec_open_password: bool,
    fonts: Vec<reader_ops::inspect::FontInfo>,
    attachments: Vec<reader_ops::inspect::Attachment>,
    page_facts: Vec<(reader_core::Size, reader_ops::inspect::PageFacts)>,
    stats_job: u64,
    stats_cancel: Option<reader_core::CancelToken>,
    stats_rx: StatsRx,
    word_stats: Option<(usize, usize)>,
    /// Reduce File Size: what the file holds now and what the reduced copy holds.
    size_now: Option<reader_ops::inspect::SizeBreakdown>,
    size_copy: Option<reader_ops::inspect::SizeBreakdown>,
    size_state: Load,
    size_copy_state: Load,
    size_highlight: Option<usize>,
    size_job: u64,
    size_cancel: Option<reader_core::CancelToken>,
    size_rx: SizeRx,
    size_copy_job: u64,
    size_copy_cancel: Option<reader_core::CancelToken>,
    size_copy_rx: SizeRx,
    /// Properties: colour spaces and annotation counts, read on a worker.
    props_job: u64,
    props_cancel: Option<reader_core::CancelToken>,
    props_rx: PropsRx,
    color_inventory: Option<reader_ops::inspect::ColorInventory>,
    annotation_counts: Vec<reader_ops::inspect::AnnotTypeCount>,
    /// Properties: hidden text (clipped, painted over, layer off, invisible), read on demand on a
    /// worker so opening Properties does not re-interpret every page.
    hidden_job: u64,
    hidden_cancel: Option<reader_core::CancelToken>,
    hidden_rx: HiddenRx,
    hidden_state: Load,
    hidden_rows: Vec<HiddenRow>,
    hidden_total: usize,
    boxes_page: usize,
    boxes_edit: TextEdit,
    boxes_unit: usize,
    attach_removed: Option<String>,
    attach_error: Option<String>,
    hint: Option<Hint>,
    /// Encrypt: mode (0 password to open, 1 restrictions only), the toggle that reveals granular
    /// permissions in password mode, the owner password, and the permission flags.
    pub enc_mode: usize,
    pub enc_restrict: bool,
    pub owner_pw: TextEdit,
    pub owner_pw2: TextEdit,
    enc_print: bool,
    enc_print_hq: bool,
    enc_copy: bool,
    enc_modify: bool,
    enc_annotate: bool,
    enc_fill_forms: bool,
    enc_assemble: bool,
    enc_accessibility: bool,
    enc_metadata: bool,
    /// Password asked for a tab: typed, shown as typed (the field's eye), and the tabs whose last
    /// try failed.
    pub ask: TextEdit,
    reveal: bool,
    tried: HashSet<u64>,
    /// The tab whose password prompt has had its field focused.
    asked: Option<u64>,
}

impl State {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let State {
            open: _, level: _, linearize: _, target: _,
            other, other_bad: _, signed: _, job: _,
            cancel: _, rx: _, result: _, pw,
            pw2, fields, before: _, fields_backup: _,
            strip_metadata: _, meta: _, error: _, props_tab: _,
            props_scroll: _, props_scroll_frames: _, inspector: _, summary: _,
            security: _, sec_open_password: _, fonts: _, attachments: _,
            page_facts: _, stats_job: _, stats_cancel: _, stats_rx: _,
            word_stats: _, size_now: _, size_copy: _, size_state: _,
            size_copy_state: _, size_highlight: _, size_job: _, size_cancel: _,
            size_rx: _, size_copy_job: _, size_copy_cancel: _, size_copy_rx: _,
            props_job: _, props_cancel: _, props_rx: _, color_inventory: _,
            annotation_counts: _, hidden_job: _, hidden_cancel: _, hidden_rx: _,
            hidden_state: _, hidden_rows: _, hidden_total: _, boxes_page: _,
            boxes_edit, boxes_unit: _, attach_removed: _, attach_error: _,
            hint: _, enc_mode: _, enc_restrict: _, owner_pw,
            owner_pw2, enc_print: _, enc_print_hq: _, enc_copy: _,
            enc_modify: _, enc_annotate: _, enc_fill_forms: _, enc_assemble: _,
            enc_accessibility: _, enc_metadata: _, ask, reveal: _,
            tried: _, asked: _,
        } = self;
        other.is_composing() || pw.is_composing() || pw2.is_composing() || fields.iter().any(|t| t.is_composing()) || boxes_edit.is_composing() || owner_pw.is_composing() || owner_pw2.is_composing() || ask.is_composing()
    }
}

// ---- Passwords ----

/// The passwords files were opened with this session, in memory only.
/// Wiped from memory when replaced or removed (security audit M-4).
static PASSWORDS: Mutex<Option<HashMap<PathBuf, zeroize::Zeroizing<String>>>> = Mutex::new(None);

pub fn password(path: &Path) -> Option<String> {
    PASSWORDS.lock().unwrap().as_ref().and_then(|m| m.get(path).map(|p| p.to_string()))
}

/// A password the person gave an agent's request or a duplicated memory tab: remembered as if typed to open it.
#[cfg(any(feature = "agents", not(feature = "fs")))]
pub(crate) fn remember_password(path: &Path, pw: String) {
    set_password(path, Some(pw));
}

fn set_password(path: &Path, pw: Option<String>) {
    let mut m = PASSWORDS.lock().unwrap();
    let m = m.get_or_insert_with(HashMap::new);
    match pw {
        Some(p) => {
            m.insert(path.to_path_buf(), zeroize::Zeroizing::new(p));
        }
        None => {
            m.remove(path);
        }
    };
}

/// AES-256 with `pw` for opening it and lifting restrictions, everything allowed.
pub fn encryption(pw: &str) -> EncryptOptions {
    EncryptOptions {
        user_password: pw.into(),
        owner_password: pw.into(),
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: true,
    }
}

/// How a save of `doc` keeps it encrypted as it was: the password it was opened with (or none, when
/// it opens without one) and its permissions (reader-ops' `crypt::kept`); an error, which fails
/// the save, when it can't be.
pub fn keep_encrypted(doc: &EditDoc, _path: &Path, o: &mut SaveOptions) -> reader_ops::Result<()> {
    if let Some(e) = reader_ops::pdf::crypt::kept(doc.source(0))? {
        o.encrypt = Some(e);
    }
    Ok(())
}

pub fn needs_password(error: &str) -> bool {
    error.contains("password-protected")
}

fn encrypted(s: &App) -> bool {
    s.tab().is_some_and(|t| {
        t.edit.editor.as_ref().map_or_else(|| password(&t.path).is_some(), |e| e.doc.source(0).trailer.encrypted)
    })
}

// ---- Menus ----

/// A document item picked from a menu (File and Edit, the thumbnails').
pub fn pick(s: &mut App, id: &str, tx: &mut Tx) {
    match id {
        "stamp" => super::stamps::open(s, super::stamps::Kind::Stamp, tx),
        "number" => super::stamps::open(s, super::stamps::Kind::Number, tx),
        "header-footer" => crate::edit::stamps::open(s, crate::edit::stamps::Kind::HeaderFooter, tx),
        "properties" => open(s, Which::Properties, tx),
        "reduce" => open(s, Which::Reduce, tx),
        "encrypt" => open(s, Which::Encrypt, tx),
        _ => {}
    }
}

fn begin(s: &mut App, which: Which) -> bool {
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return false;
    }
    close(s);
    s.popup = None;
    let st = &mut s.edit.dc;
    st.open = Some(which);
    st.error = None;
    true
}

pub fn open(s: &mut App, which: Which, tx: &mut Tx) {
    if which == Which::Reduce {
        let level = s.edit.dc.level;
        let linearize = reduce_default_linearize(s);
        open_reduce(s, level, linearize, tx);
        return;
    }
    if !begin(s, which) {
        return;
    }
    match which {
        Which::Reduce => {}
        Which::Encrypt => {
            reset_encrypt(s, false);
            tx.focus_when_shown("doc-pw", false);
        }
        Which::Properties => {
            super::accessibility::ensure_cached(s);
            setup_properties(s, PropsTab::Info, false, PropsSection::Top, tx);
        }
    }
}

fn reduce_default_linearize(s: &App) -> bool {
    if let Some(summary) = s.edit.dc.summary.as_ref() {
        return summary.linearized;
    }
    load_inspector(s).map(|insp| insp.summary().linearized).unwrap_or(false)
}

/// Open Reduce File Size at `level`, with Fast web view from `linearize`.
pub fn open_reduce(s: &mut App, level: usize, linearize: bool, tx: &mut Tx) {
    let _ = tx;
    if !begin(s, Which::Reduce) {
        return;
    }
    open_reduce_ready(s, level, linearize);
}

fn open_reduce_ready(s: &mut App, level: usize, linearize: bool) {
    let signed = s.tab().and_then(|t| t.edit.editor.as_ref()).is_some_and(|e| e.doc.signatures() > 0);
    {
        let st = &mut s.edit.dc;
        st.level = level.min(TARGET);
        st.linearize = linearize;
        if st.target == 0 {
            st.target = PRESETS[1];
        }
        (st.other, st.other_bad) = (TextEdit::new(""), false);
        st.signed = signed;
        st.size_now = None;
        st.size_state = Load::Loading;
        st.size_highlight = None;
        clear_size_copy(st);
    }
    start_size_breakdown(s);
    start_compress(s);
}

/// Open Properties on `tab`. With `strip_checked`, Remove all metadata starts checked and the
/// four Info fields empty, their values kept to restore if it is unchecked.
pub fn open_properties_tab(s: &mut App, tab: PropsTab, strip_checked: bool, tx: &mut Tx) {
    if !begin(s, Which::Properties) {
        return;
    }
    setup_properties(s, tab, strip_checked, PropsSection::Top, tx);
}

/// Open Properties on `tab`, scrolled to the named section of the Pages tab.
pub fn open_properties_section(s: &mut App, tab: PropsTab, section: PropsSection, tx: &mut Tx) {
    if !begin(s, Which::Properties) {
        return;
    }
    setup_properties(s, tab, false, section, tx);
}

/// Open Encrypt in Restrictions only mode: an owner password and granular permissions, with no
/// password to open.
pub fn open_encrypt_restrict(s: &mut App, tx: &mut Tx) {
    if !begin(s, Which::Encrypt) {
        return;
    }
    reset_encrypt(s, true);
    tx.focus_when_shown("doc-owner-pw", false);
}

fn set_enc_defaults(st: &mut State, restrict_mode: bool) {
    st.enc_print = true;
    st.enc_print_hq = true;
    st.enc_copy = false;
    st.enc_modify = false;
    st.enc_annotate = true;
    st.enc_fill_forms = true;
    st.enc_assemble = false;
    st.enc_accessibility = true;
    st.enc_metadata = !restrict_mode;
}

fn reset_encrypt(s: &mut App, restrict_mode: bool) {
    let st = &mut s.edit.dc;
    st.enc_mode = if restrict_mode { 1 } else { 0 };
    st.enc_restrict = false;
    st.pw = TextEdit::new("");
    st.pw2 = TextEdit::new("");
    st.owner_pw = TextEdit::new("");
    st.owner_pw2 = TextEdit::new("");
    st.error = None;
    set_enc_defaults(st, restrict_mode);
}

fn close(s: &mut App) {
    let st = &mut s.edit.dc;
    st.open = None;
    st.job += 1;
    if let Some(c) = st.cancel.take() {
        c.cancel();
    }
    st.stats_job += 1;
    if let Some(c) = st.stats_cancel.take() {
        c.cancel();
    }
    st.rx = None;
    st.stats_rx = None;
    st.result = None;
    st.size_job += 1;
    if let Some(c) = st.size_cancel.take() {
        c.cancel();
    }
    st.size_rx = None;
    st.size_now = None;
    st.size_state = Load::Idle;
    clear_size_copy(st);
    st.props_job += 1;
    if let Some(c) = st.props_cancel.take() {
        c.cancel();
    }
    st.props_rx = None;
    st.color_inventory = None;
    st.annotation_counts.clear();
    st.hidden_job += 1;
    if let Some(c) = st.hidden_cancel.take() {
        c.cancel();
    }
    st.hidden_rx = None;
    st.hidden_state = Load::Idle;
    st.hidden_rows.clear();
    st.hidden_total = 0;
    st.props_scroll = None;
    st.props_scroll_frames = 0;
    st.linearize = false;
    st.pw = TextEdit::new("");
    st.pw2 = TextEdit::new("");
    st.owner_pw = TextEdit::new("");
    st.owner_pw2 = TextEdit::new("");
    st.inspector = None;
    st.summary = None;
    st.security = None;
    st.fonts.clear();
    st.attachments.clear();
    st.page_facts.clear();
    st.word_stats = None;
    st.attach_removed = None;
    st.attach_error = None;
}

// ---- Reduce File Size ----

fn levels() -> [&'static str; 4] {
    [t::reduce_lossless(), t::reduce_balanced(), t::reduce_smallest(), t::reduce_target()]
}

/// The level that makes the finest copy under a size (Target size), after the three.
const TARGET: usize = 3;

/// Target size's presets, in binary megabytes as the core counts them (upload limits).
const PRESETS: [u64; 4] = [1 << 20, 2 << 20, 5 << 20, 10 << 20];

/// A size Target size was given, as it's shown: whole megabytes or kilobytes as such ("2 MB").
fn target_text(n: u64) -> String {
    match n {
        n if n >= 1 << 20 && n % (1 << 20) == 0 => t::size_mb(n >> 20),
        n if (1 << 10..1 << 20).contains(&n) && n % (1 << 10) == 0 => t::size_kb(n >> 10),
        n => size_text(n),
    }
}

/// What's typed in Target size's field, in bytes. A number alone is in MB, as the presets are,
/// and a unit as the sizes show it (Mo, МБ) counts as the core's (500K, 1.5 MB, 2MiB) does.
fn typed_size(typed: &str) -> Option<u64> {
    let mut v = typed.trim().replace(',', ".").to_lowercase();
    for (shown, unit) in [(t::size_mb(""), "mb"), (t::size_kb(""), "kb")] {
        let shown = shown.trim().to_lowercase();
        if !shown.is_empty() && v.ends_with(&shown) {
            v = format!("{}{unit}", &v[..v.len() - shown.len()]);
        }
    }
    if v.ends_with(|c: char| c.is_ascii_digit() || c == '.') {
        v.push_str("mb");
    }
    edit::compress::parse_target_size(&v).ok()
}

/// A Target size preset picked: its copy, at once; the field's size goes.
fn pick_target(s: &mut App, size: u64) {
    let st = &mut s.edit.dc;
    (st.other, st.other_bad) = (TextEdit::new(""), false);
    if st.target != size || st.result.is_none() {
        st.target = size;
        start_compress(s);
    }
}

/// Apply (or Return) in Target size's field: the copy for the size typed, or why it isn't one.
fn apply_other(s: &mut App) {
    let st = &mut s.edit.dc;
    let Some(size) = typed_size(&st.other.text) else {
        st.other_bad = true;
        return;
    };
    st.other_bad = false;
    if st.target != size || st.result.is_none() {
        st.target = size;
        start_compress(s);
    }
}

fn start_compress(s: &mut App) {
    let (level, target, linearize) = (s.edit.dc.level, s.edit.dc.target, s.edit.dc.linearize);
    let Some(tab) = s.tab() else { return };
    let path = tab.path.clone();
    let Some(ed) = super::editor(s) else { return };
    let doc = ed.doc.clone();
    let st = &mut s.edit.dc;
    st.job += 1;
    st.result = None;
    clear_size_copy(st);
    let job = st.job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.rx = Some(rx);
    crate::background::spawn("compress", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Edit);
            let r = compress(doc, &path, level, target, linearize, job, &cancel);
            let _ = tx.send((job, r));
            crate::boot::wake();
        })
        .expect("spawn compress");
}

fn clear_size_copy(st: &mut State) {
    st.size_copy = None;
    st.size_copy_state = Load::Idle;
    st.size_copy_job += 1;
    if let Some(old) = st.size_copy_cancel.take() {
        old.cancel();
    }
    st.size_copy_rx = None;
}

/// Open an inspector for reading one document's contents, shared with the preview's parsed PDF
/// when it has one.
fn inspector_from(doc: Option<&reader_core::Document>, path: &Path, pw: Option<&str>) -> Result<reader_ops::inspect::Inspector, String> {
    if let Some(pdf) = doc.and_then(|d| d.engine_pdf()) {
        return Ok(reader_ops::inspect::Inspector::from_engine(pdf));
    }
    let bytes = crate::files::bytes(path).map_err(|e| e.to_string())?;
    reader_ops::inspect::Inspector::open(Arc::new(bytes), pw).map_err(|e| e.to_string())
}

fn start_size_breakdown(s: &mut App) {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let pw = password(&path);
    let st = &mut s.edit.dc;
    st.size_now = None;
    st.size_state = Load::Loading;
    st.size_job += 1;
    let job = st.size_job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.size_cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.size_rx = Some(rx);
    crate::background::spawn("size-breakdown", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Text);
            let r = match inspector_from(Some(&doc), &path, pw.as_deref()) {
                Ok(insp) => insp.size_breakdown(&cancel).map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            let _ = tx.send((job, r));
            crate::boot::wake();
        })
        .expect("spawn size breakdown");
}

fn start_size_breakdown_copy(s: &mut App, temp: PathBuf) {
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let pw = password(&path);
    let st = &mut s.edit.dc;
    st.size_copy = None;
    st.size_copy_state = Load::Loading;
    st.size_copy_job += 1;
    let job = st.size_copy_job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.size_copy_cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.size_copy_rx = Some(rx);
    crate::background::spawn("size-breakdown-copy", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Text);
            let r = match crate::files::bytes(&temp)
                .map_err(|e| e.to_string())
                .and_then(|bytes| reader_ops::inspect::Inspector::open(Arc::new(bytes), pw.as_deref()).map_err(|e| e.to_string()))
            {
                Ok(insp) => insp.size_breakdown(&cancel).map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            let _ = tx.send((job, r));
            crate::boot::wake();
        })
        .expect("spawn size breakdown copy");
}

/// Write `doc` reduced to a file beside `path`, checked to open with every page: at `level`, or
/// for `TARGET` the finest copy under `target` bytes.
fn compress(doc: EditDoc, path: &Path, level: usize, target: u64, linearize: bool, job: u64, cancel: &reader_core::CancelToken) -> Result<Compressed, String> {
    use edit::compress::Failed;
    // A random name beside the file (the save renames over it): nothing can be planted there ahead.
    let temp = crate::files::temp_beside(path, &format!("compress{job}"));
    let made = match level {
        TARGET => crate::files::reduce_to_target_with_options(&doc, target, linearize, &temp, cancel).map(|t| (t.reduced, Some((t.target_bytes, t.met)))),
        _ => crate::files::reduce_with_options(&doc, edit::compress::Level::ALL[level], linearize, &temp, cancel).map(|r| (r, None)),
    };
    match made {
        Ok((reduced, fit)) => Ok(Compressed { temp, reduced, fit }),
        // Only for a job no longer wanted: poll drops its result.
        Err(Failed::Cancelled) => Err(String::new()),
        Err(Failed::Write(e)) => Err(e.to_string()),
        Err(Failed::DoesntOpen(e)) => Err(t::result_doesnt_open(e)),
        Err(Failed::PageCount { got, want }) => Err(t::result_page_count(got as u64, want)),
    }
}

/// Results from the compress, breakdown, text-stats and properties workers, and expired hints.
/// True when the dialog changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    let mut copy_ready: Option<PathBuf> = None;
    let mut copy_clear = false;
    {
        let st = &mut s.edit.dc;
        if let Some(rx) = &st.rx {
            while let Ok((job, r)) = rx.try_recv() {
                // A stale copy is dropped, and so removed, here.
                if job == st.job && st.open == Some(Which::Reduce) {
                    match &r {
                        Ok(c) => copy_ready = Some(c.temp.clone()),
                        Err(_) => copy_clear = true,
                    }
                    st.result = Some(r);
                    changed = true;
                }
            }
        }
        let mut size_done = false;
        if let Some(rx) = &st.size_rx {
            while let Ok((job, r)) = rx.try_recv() {
                if job == st.size_job && st.open == Some(Which::Reduce) {
                    size_done = true;
                    match r {
                        Ok(Some(b)) => {
                            st.size_now = Some(b);
                            st.size_state = Load::Ready;
                        }
                        _ => st.size_state = Load::Failed,
                    }
                    changed = true;
                }
            }
        }
        if size_done {
            st.size_rx = None;
        }
        let mut copy_done = false;
        if let Some(rx) = &st.size_copy_rx {
            while let Ok((job, r)) = rx.try_recv() {
                if job == st.size_copy_job && st.open == Some(Which::Reduce) {
                    copy_done = true;
                    match r {
                        Ok(Some(b)) => {
                            st.size_copy = Some(b);
                            st.size_copy_state = Load::Ready;
                        }
                        _ => st.size_copy_state = Load::Failed,
                    }
                    changed = true;
                }
            }
        }
        if copy_done {
            st.size_copy_rx = None;
        }
        let mut stats_done = false;
        if let Some(rx) = &st.stats_rx {
            while let Ok((job, r)) = rx.try_recv() {
                if job == st.stats_job && st.open == Some(Which::Properties) {
                    st.word_stats = r;
                    stats_done = true;
                    changed = true;
                }
            }
        }
        if stats_done {
            st.stats_rx = None;
        }
        let mut props_done = false;
        if let Some(rx) = &st.props_rx {
            while let Ok((job, color, annots)) = rx.try_recv() {
                if job == st.props_job && st.open == Some(Which::Properties) {
                    st.color_inventory = color;
                    st.annotation_counts = annots;
                    props_done = true;
                    changed = true;
                }
            }
        }
        if props_done {
            st.props_rx = None;
        }
        let mut hidden_done = false;
        if let Some(rx) = &st.hidden_rx {
            while let Ok((job, r)) = rx.try_recv() {
                if job == st.hidden_job && st.open == Some(Which::Properties) {
                    match r {
                        Ok((rows, total)) => {
                            st.hidden_rows = rows;
                            st.hidden_total = total;
                            st.hidden_state = Load::Ready;
                        }
                        Err(_) => {
                            st.hidden_rows.clear();
                            st.hidden_total = 0;
                            st.hidden_state = Load::Failed;
                        }
                    }
                    hidden_done = true;
                    changed = true;
                }
            }
        }
        if hidden_done {
            st.hidden_rx = None;
        }
        if st.open == Some(Which::Properties) && st.props_tab == PropsTab::Pages {
            if let Some(key) = st.props_scroll {
                if props_done || (key == "props-hidden" && hidden_done) {
                    st.props_scroll_frames = st.props_scroll_frames.max(2);
                }
                if st.props_scroll_frames > 0 {
                    st.props_scroll_frames -= 1;
                    tx.scroll_key_to(key, 0.0);
                    changed = true;
                    if st.props_scroll_frames > 0 {
                        tx.wake_after(std::time::Duration::ZERO);
                    }
                }
                let waiting = st.props_rx.is_some() || (key == "props-hidden" && st.hidden_rx.is_some());
                if st.props_scroll_frames == 0 && !waiting {
                    st.props_scroll = None;
                }
            }
        } else {
            st.props_scroll = None;
            st.props_scroll_frames = 0;
        }
        if let Some(hint) = &st.hint
            && Instant::now() >= hint.at + HINT_SHOWN
        {
            st.hint = None;
            changed = true;
        }
    }
    if s.edit.dc.open == Some(Which::Reduce) {
        if let Some(temp) = copy_ready {
            start_size_breakdown_copy(s, temp);
        } else if copy_clear {
            clear_size_copy(&mut s.edit.dc);
        }
    }
    changed
}

/// Put the reduced copy at `dest`. The tab stays on its file, unless the save sheet's Replace
/// made `dest` that file.
fn finish_compress(s: &mut App, target: crate::files::Target) {
    let i = s.active;
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let Some(Ok(c)) = s.edit.dc.result.take() else { return };
    let moved = crate::files::put(&c.temp, &target);
    let (size, images) = (c.reduced.after, c.reduced.images);
    drop(c);
    let dest = match moved {
        Ok(dest) => dest,
        Err(e) => {
            s.edit.error = Some(t::cant_write(crate::files::name(&target), e));
            return;
        }
    };
    if s.trace {
        eprintln!("trace: {:>7.1} ms reduced copy {} written, {} bytes ({} images)", crate::app::process_ms(), dest.display(), size, images);
    }
    if dest != path
        && let Some(pw) = password(&path)
    {
        set_password(&dest, Some(pw));
    }
    close(s);
    if dest == path {
        crate::recovery::saved(s, i);
        super::reopen(s, i, dest);
    }
}

fn save_copy(s: &mut App, tx: &mut Tx) {
    let stem = s.tab().and_then(|t| t.path.file_stem().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
    let options = FileDialogOptions { title: t::reduce_save_title().into(), file_name: Some(t::reduce_file_name(stem)), ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, |s: &mut App, target, _tx| finish_compress(s, target));
}

pub fn size_text(n: u64) -> String {
    reader_i18n::size(n)
}

fn reduce_body_h(s: &App) -> f32 {
    let win_h = if s.viewport[1] > 0.0 { s.viewport[1] } else { crate::WINDOW.1 };
    (win_h - 216.0).clamp(320.0, 436.0)
}

fn size_category_name(cat: usize) -> &'static str {
    match cat {
        0 => t::size_cat_images(),
        1 => t::size_cat_fonts(),
        2 => t::size_cat_content(),
        3 => t::size_cat_metadata(),
        4 => t::size_cat_attachments(),
        5 => t::size_cat_annots(),
        _ => t::size_cat_structure(),
    }
}

fn size_neutral_color(k: &Kit) -> rune::Color {
    k.metrics.checkbox.as_ref().and_then(|c| c.unchecked_border).unwrap_or(k.c.icon_base)
}

fn largest_size_category(b: &reader_ops::inspect::SizeBreakdown) -> Option<usize> {
    let mut best = 0usize;
    let mut best_val = 0u64;
    let mut found = false;
    for (i, &v) in b.by_category.iter().enumerate() {
        if !found || v > best_val {
            best = i;
            best_val = v;
            found = true;
        }
    }
    found.then_some(best)
}

fn size_bar_row(prefix: &str, label: &str, data: Option<&reader_ops::inspect::SizeBreakdown>, highlight: usize, max_total: u64, neutral: rune::Color, k: &Kit) -> El {
    let scale = max_total.max(1) as f64;
    let bar_total = data.map_or(0u64, |b| b.by_category.iter().copied().fold(0u64, |a, v| a.saturating_add(v)));
    let frac = (bar_total as f64 / scale).clamp(0.0, 1.0) as f32;
    let mut inner = row().h(10.0).gap(2.0).w_frac(frac).clip_rounded(3.0);
    if let Some(b) = data
        && bar_total > 0
    {
        let mut segments: Vec<(usize, u64)> = b
            .by_category
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, bytes)| bytes > 0)
            .collect();
        segments.sort_by(|&(a, ba), &(b, bb)| bb.cmp(&ba).then(a.cmp(&b)));
        for (cat, bytes) in segments {
            let weight = (bytes as f64 / bar_total as f64 * 100.0) as f32;
            let fill = if cat == highlight { k.c.bg_accent } else { neutral };
            let key = format!("{prefix}-seg-{cat}");
            let tip = t::size_bytes_tip(bytes);
            let cat_label = size_category_name(cat);
            let seg = el()
                .key(key)
                .h(10.0)
                .grow(weight.max(0.0001))
                .min_w(0.0)
                .fill(fill)
                .help(tip)
                .label(cat_label.to_string())
                .on_hover_change(move |s: &mut App, over: bool, _tx: &mut Tx| {
                    if over {
                        s.edit.dc.size_highlight = Some(cat);
                    }
                })
                .on_press(move |s: &mut App| s.edit.dc.size_highlight = Some(cat));
            inner = inner.child(seg);
        }
    }
    let track = row()
        .h(10.0)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .radius(3.0)
        .clip_rounded(3.0)
        .fill(k.c.layer_02)
        .child(inner);
    row()
        .key(format!("{prefix}-row"))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(label.to_string()).font(k.ty.small).color(k.c.text_muted).w(36.0))
        .child(track)
}

fn size_breakdown_section(st: &State, k: &Kit) -> El {
    let c = &k.c;
    let mut section = col().w_full().gap(4.0).key("size-breakdown").pt(2.0);
    let total_text = st.size_now.as_ref().map(|b| size_text(b.total_bytes)).unwrap_or_default();
    section = section.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(t::size_heading()).font(k.ty.small_medium).color(c.text_base).grow(1.0))
            .child(text(total_text).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_muted)),
    );
    let highlight = st.size_highlight.or_else(|| st.size_now.as_ref().and_then(largest_size_category)).unwrap_or(0);
    let (readout, readout_color) = match st.size_state {
        Load::Loading | Load::Idle => (t::size_reading().to_string(), c.text_muted),
        Load::Failed => (t::size_failed().to_string(), c.danger.fg),
        Load::Ready => match &st.size_now {
            Some(b) => {
                let bytes = b.by_category.get(highlight).copied().unwrap_or(0);
                let share = b.shares_percent().get(highlight).copied().unwrap_or(0);
                (t::size_readout(size_category_name(highlight), size_text(bytes), share), c.text_base)
            }
            None => (t::size_failed().to_string(), c.danger.fg),
        },
    };
    section = section.child(
        text(readout)
            .font(k.ty.ui.features(crate::chrome::TNUM))
            .color(readout_color)
            .wrap()
            .w_full()
            .key("size-readout"),
    );
    let neutral = size_neutral_color(k);
    let max_total = st
        .size_now
        .as_ref()
        .map_or(0, |b| b.total_bytes)
        .max(st.size_copy.as_ref().map_or(0, |b| b.total_bytes))
        .max(1);
    section = section.child(
        col()
            .w_full()
            .gap(3.0)
            .key("size-bars")
            .child(size_bar_row("size-bar-now", t::size_bar_now(), st.size_now.as_ref(), highlight, max_total, neutral, k))
            .child(size_bar_row("size-bar-copy", t::size_bar_copy(), st.size_copy.as_ref(), highlight, max_total, neutral, k)),
    );
    let now_bytes = st.size_now.as_ref().map_or([0u64; 7], |b| b.by_category);
    let shares = st.size_now.as_ref().map_or([0u8; 7], |b| b.shares_percent());
    let mut order: Vec<usize> = (0..7).collect();
    order.sort_by(|&a, &b| now_bytes[b].cmp(&now_bytes[a]).then(a.cmp(&b)));
    let num = k.ty.small.features(crate::chrome::TNUM);
    let mut table = col().w_full().gap(2.0).key("size-table");
    table = table.child(
        row()
            .w_full()
            .gap(8.0)
            .child(text(t::size_col_category()).font(k.ty.small).color(c.text_muted).grow(1.0))
            .child(text(t::size_col_size()).font(k.ty.small).color(c.text_muted).w(70.0).align(rune::Align::End))
            .child(text(t::size_col_share()).font(k.ty.small).color(c.text_muted).w(44.0).align(rune::Align::End))
            .child(text(t::size_col_copy()).font(k.ty.small).color(c.text_muted).w(70.0).align(rune::Align::End)),
    );
    for cat in order {
        let bytes = now_bytes[cat];
        let share = shares[cat];
        let copy_bytes = st.size_copy.as_ref().map(|b| b.by_category[cat]);
        let size_txt = if bytes == 0 { t::size_none().to_string() } else { size_text(bytes) };
        let copy_txt = match copy_bytes {
            None => String::new(),
            Some(0) => t::size_none().to_string(),
            Some(n) => size_text(n),
        };
        let selected = highlight == cat;
        let cat_name = size_category_name(cat);
        let tip = t::size_bytes_tip(bytes);
        let row_el = row()
            .key(format!("size-row-{cat}"))
            .w_full()
            .gap(8.0)
            .center_y()
            .radius(4.0)
            .px(4.0)
            .py(2.0)
            .fill(if selected { rune::Color { a: 0.08, ..c.bg_accent } } else { rune::Color::TRANSPARENT })
            .help(tip)
            .on_hover_change(move |s: &mut App, over: bool, _tx: &mut Tx| {
                if over {
                    s.edit.dc.size_highlight = Some(cat);
                }
            })
            .on_press(move |s: &mut App| s.edit.dc.size_highlight = Some(cat))
            .child(text(cat_name.to_string()).font(k.ty.small).color(if selected { c.text_base } else { c.text_muted }).grow(1.0).min_w(0.0))
            .child(text(size_txt).font(num).color(if bytes == 0 { c.text_muted } else { c.text_base }).w(70.0).align(rune::Align::End))
            .child(text(format!("{share}%")).font(num).color(c.text_muted).w(44.0).align(rune::Align::End))
            .child(text(copy_txt).font(num).color(c.text_muted).w(70.0).align(rune::Align::End));
        table = table.child(row_el);
    }
    section = section.child(table);
    if let Some(b) = &st.size_now
        && b.incremental_updates > 0
        && b.superseded_bytes.saturating_mul(20) >= b.total_bytes
    {
        section = section.child(
            text(t::size_superseded(size_text(b.superseded_bytes), b.incremental_updates as u64))
                .font(k.ty.small)
                .color(c.text_muted)
                .wrap()
                .w_full()
                .key("size-superseded"),
        );
    }
    section
}

fn compress_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let what = [t::reduce_lossless_about(), t::reduce_balanced_about(), t::reduce_smallest_about(), t::reduce_target_about()][st.level];
    let pick = SegmentedControl::new(&levels(), Some(st.level)).width(None).label(t::reduce_compression()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
        if s.edit.dc.level != i {
            s.edit.dc.level = i;
            start_compress(s);
        }
    });
    let (outcome, ready) = match &st.result {
        None => (t::reduce_working().to_string(), false),
        Some(Err(e)) => (t::reduce_cant(e), false),
        // Target size: whether it fits, said as it is; the smallest readable copy still too
        // large is offered when it's smaller, since it's the nearest there is.
        Some(Ok(Compressed { reduced: r, fit: Some((target, met)), .. })) => match met {
            true if !r.smaller() => (t::reduce_target_already(size_text(r.before), target_text(*target)), false),
            true => (t::reduce_target_met(size_text(r.before), size_text(r.after), format_args!("{:.0}", r.percent_smaller()), target_text(*target)), true),
            false => (t::reduce_target_missed(size_text(r.after), target_text(*target)), r.smaller()),
        },
        Some(Ok(c)) if !c.reduced.smaller() => (t::reduce_no_smaller(size_text(c.reduced.before)), false),
        Some(Ok(c)) => {
            let r = c.reduced;
            (t::reduce_smaller(size_text(r.before), size_text(r.after), format_args!("{:.0}", r.percent_smaller())), true)
        }
    };
    let mut inner = col()
        .w_full()
        .gap(8.0)
        .child(pick.build(k).key("compress-level"))
        .child(text(what).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    // Fixed 50 pt slot: switching to and from Target size never moves the outcome or the bottom.
    let mut slot = row().w_full().h(50.0).items_center();
    if st.level == TARGET {
        slot = slot.child(target_row(st, k));
    }
    inner = inner.child(slot);
    if st.level == TARGET && st.other_bad {
        inner = inner.child(crate::chrome::inline_error("reduce-other-error", t::reduce_target_invalid().into(), k).w_full());
    }
    inner = inner.child(
        text(outcome)
            .font(k.ty.ui_medium.features(crate::chrome::TNUM))
            .color(if ready { k.c.text_base } else { k.c.text_muted })
            .wrap()
            .w_full()
            .key("compress-size"),
    );
    let linearize = Checkbox::new(st.linearize)
        .label(t::reduce_linearize())
        .on_toggle(|s: &mut App| {
            s.edit.dc.linearize = !s.edit.dc.linearize;
            start_compress(s);
        })
        .build(k)
        .key("reduce-linearize");
    inner = inner.child(
        col()
            .w_full()
            .gap(2.0)
            .child(linearize)
            .child(text(t::reduce_linearize_help()).font(k.ty.small).color(k.c.text_muted).wrap().w_full().pl(24.0)),
    );
    // A signed file's copy keeps no signature (it's a rewrite): said where the outcome is, not as
    // another dialog, since Save copy leaves the signed file as it is.
    if st.signed {
        inner = inner.child(text(t::reduce_signed()).font(k.ty.small).color(k.c.warning.fg).wrap().w_full().key("reduce-signed"));
    }
    if s.tab().is_some_and(|t| t.edit.dirty()) {
        inner = inner.child(text(t::reduce_unsaved_kept()).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    }
    inner = inner.child(size_breakdown_section(st, k));
    let scroll = col()
        .key("reduce-scroll")
        .w_full()
        .h(reduce_body_h(s))
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .child(inner);
    let body = col().w_full().px(16.0).gap(8.0).child(scroll);
    // Working out the size: busy. No smaller copy to save: no button.
    let working = st.result.is_none();
    let cancel_label = if working || ready { t::cancel() } else { t::close() };
    let actions = actions(k)
        .child(Button::new(cancel_label).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
        .children((working || ready).then(|| crate::chrome::busy_button(t::reduce_save_copy(), working, ButtonVariant::Submit, k).on_press(save_copy).build(k).key("reduce-ok")));
    d.child(body).child(actions)
}

/// Target size's sizes: the presets, the one picked starting its copy at once, then a field for
/// another, checked as it's typed and tried on Apply or Return (each try is several copies, so
/// never on a keystroke).
fn target_row(st: &State, k: &Kit) -> El {
    let names = PRESETS.map(target_text);
    let picked = PRESETS.iter().position(|&p| p == st.target);
    let presets = SegmentedControl::new(&names, picked).fit().label(t::reduce_target_sizes()).on_pick(|s: &mut App, i, _tx: &mut Tx| pick_target(s, PRESETS[i]));
    let other = TextInput::new(&st.other)
        .placeholder(t::reduce_target_other())
        .label(t::reduce_target_other())
        .text_style(k.ty.ui.features(crate::chrome::TNUM))
        .height(28.0)
        .width(None)
        .invalid(st.other_bad)
        .on_edit(|s: &mut App| &mut s.edit.dc.other)
        .on_change(|s: &mut App, _tx: &mut Tx| {
            let typed = s.edit.dc.other.text.trim().to_string();
            s.edit.dc.other_bad = !typed.is_empty() && typed_size(&typed).is_none();
        })
        .on_submit(|s: &mut App, _tx: &mut Tx| apply_other(s));
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(presets.build(k).key("reduce-presets"))
        .child(other.build(k).key("reduce-other").grow(1.0).min_w(0.0))
        .child(Button::new(t::apply()).variant(ButtonVariant::Outline).control_size(ControlSize::Large).on_press(apply_other).build(k).key("reduce-other-apply"))
}

// ---- Passwords: encrypt, change, remove ----

/// The document saved with `opts` (none: password removed) where it is. In the browser a file
/// opened has nowhere to be written back (files.rs): it asks where first, as Save does.
fn write_protected(s: &mut App, opts: Option<EncryptOptions>, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if crate::files::has_place(&tab.path) {
        let path = tab.path.clone();
        return write_protected_to(s, opts, path);
    }
    let (id, name) = (tab.id, tab.path.file_name().map(|n| crate::files::pdf_file_name(&n.to_string_lossy())));
    let options = FileDialogOptions { title: t::save_as_title().into(), file_name: name, ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| {
        if s.tab().is_some_and(|t| t.id == id) {
            write_protected_to(s, opts, crate::files::path_of(&target));
        }
    });
}

fn write_protected_to(s: &mut App, opts: Option<EncryptOptions>, path: PathBuf) {
    let i = s.active;
    let in_place = s.tab().is_some_and(|t| t.path == path);
    super::forms::commit(s);
    let Some(ed) = super::editor(s) else { return };
    let o = SaveOptions { mode: SaveMode::Rewrite, encrypt: opts, ..Default::default() };
    let t0 = rune::time::now();
    // A file restricted with no password to open opens with none; remember the owner password
    // (when given) for editing it, while opening the document itself as anyone can.
    let open_pw = o.encrypt.as_ref().map(|e| e.user_password.clone()).filter(|p| !p.is_empty());
    let remembered = o.encrypt.as_ref().map(|e| if e.user_password.is_empty() { e.owner_password.clone() } else { e.user_password.clone() });
    // Through `files`, as every save: in the browser the file is held in the page.
    let r = crate::files::save_doc(&ed.doc, &path, in_place, &o)
        .map_err(|e| e.to_string())
        .and_then(|_| crate::files::open_document(&path, open_pw.as_deref()).map_err(t::result_doesnt_open));
    match r {
        Ok(_) => {
            if s.trace {
                let what = match &o.encrypt {
                    Some(e) if e.user_password.is_empty() => "restricted",
                    Some(_) => "encrypted",
                    None => "password removed",
                };
                eprintln!("trace: {:>7.1} ms saved {} ({what}) in {:.1} ms", crate::app::process_ms(), path.display(), t0.elapsed().as_secs_f32() * 1000.0);
            }
            set_password(&path, remembered);
            close(s);
            crate::recovery::saved(s, i);
            super::reopen(s, i, path);
        }
        Err(e) => s.edit.dc.error = Some(t::not_saved(e)),
    }
}

fn all_perms(st: &State) -> bool {
    st.enc_print && st.enc_print_hq && st.enc_copy && st.enc_modify && st.enc_annotate && st.enc_fill_forms && st.enc_assemble && st.enc_accessibility
}

fn encrypt_options(st: &State) -> Result<EncryptOptions, String> {
    if st.enc_mode == 1 {
        let owner = st.owner_pw.text.clone();
        let owner2 = st.owner_pw2.text.clone();
        if owner.is_empty() {
            return Err(t::password_needed().into());
        }
        if owner != owner2 {
            return Err(t::passwords_differ().into());
        }
        if all_perms(st) {
            return Err(t::enc_err_nothing_restricted().into());
        }
        return Ok(EncryptOptions {
            user_password: String::new(),
            owner_password: owner,
            print: st.enc_print,
            print_high_quality: st.enc_print_hq,
            modify: st.enc_modify,
            copy: st.enc_copy,
            annotate: st.enc_annotate,
            fill_forms: st.enc_fill_forms,
            accessibility: st.enc_accessibility,
            assemble: st.enc_assemble,
            encrypt_metadata: false,
        });
    }
    let pw = st.pw.text.clone();
    let pw2 = st.pw2.text.clone();
    if pw.is_empty() {
        return Err(t::password_needed().into());
    }
    if pw != pw2 {
        return Err(t::passwords_differ().into());
    }
    if st.enc_restrict {
        let owner = st.owner_pw.text.clone();
        let owner2 = st.owner_pw2.text.clone();
        if owner.is_empty() {
            return Err(t::password_needed().into());
        }
        if owner != owner2 {
            return Err(t::passwords_differ().into());
        }
        if owner == pw {
            return Err(t::enc_err_same_password().into());
        }
        if all_perms(st) {
            return Err(t::enc_err_nothing_restricted().into());
        }
        return Ok(EncryptOptions {
            user_password: pw,
            owner_password: owner,
            print: st.enc_print,
            print_high_quality: st.enc_print_hq,
            modify: st.enc_modify,
            copy: st.enc_copy,
            annotate: st.enc_annotate,
            fill_forms: st.enc_fill_forms,
            accessibility: st.enc_accessibility,
            assemble: st.enc_assemble,
            encrypt_metadata: st.enc_metadata,
        });
    }
    Ok(EncryptOptions {
        user_password: pw.clone(),
        owner_password: pw,
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: st.enc_metadata,
    })
}

fn encrypt(s: &mut App, tx: &mut Tx) {
    match encrypt_options(&s.edit.dc) {
        Ok(opts) => {
            s.edit.dc.error = None;
            write_protected(s, Some(opts), tx);
        }
        Err(e) => s.edit.dc.error = Some(e),
    }
}

fn secure(edit: &TextEdit, key: &str, label: &str, pick: fn(&mut App) -> &mut TextEdit, k: &Kit) -> El {
    TextInput::new(edit).secure().label(label).width(None).on_edit(pick).on_change(|s: &mut App, _tx: &mut Tx| s.edit.dc.error = None).on_submit(encrypt).build(k).key(key.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Perm {
    Print,
    PrintHq,
    Copy,
    Modify,
    Annotate,
    Fill,
    Assemble,
    Accessibility,
}

fn perm_on(st: &State, p: Perm) -> bool {
    match p {
        Perm::Print => st.enc_print,
        Perm::PrintHq => st.enc_print_hq,
        Perm::Copy => st.enc_copy,
        Perm::Modify => st.enc_modify,
        Perm::Annotate => st.enc_annotate,
        Perm::Fill => st.enc_fill_forms,
        Perm::Assemble => st.enc_assemble,
        Perm::Accessibility => st.enc_accessibility,
    }
}

fn set_perm(st: &mut State, p: Perm, on: bool) {
    match p {
        Perm::Print => st.enc_print = on,
        Perm::PrintHq => st.enc_print_hq = on,
        Perm::Copy => st.enc_copy = on,
        Perm::Modify => st.enc_modify = on,
        Perm::Annotate => st.enc_annotate = on,
        Perm::Fill => st.enc_fill_forms = on,
        Perm::Assemble => st.enc_assemble = on,
        Perm::Accessibility => st.enc_accessibility = on,
    }
}

fn perm_box(st: &State, k: &Kit, key: &'static str, label: &str, p: Perm) -> El {
    Checkbox::new(perm_on(st, p))
        .label(label)
        .on_toggle(move |s: &mut App| {
            let next = !perm_on(&s.edit.dc, p);
            set_perm(&mut s.edit.dc, p, next);
            if p == Perm::Print && !next {
                set_perm(&mut s.edit.dc, Perm::PrintHq, false);
            }
            if p == Perm::PrintHq && next {
                set_perm(&mut s.edit.dc, Perm::Print, true);
            }
            s.edit.dc.error = None;
        })
        .build(k)
        .key(key)
}

fn encrypt_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let restrict_mode = st.enc_mode == 1;
    let labels = [t::enc_mode_open(), t::enc_mode_restrict()];
    let mode = SegmentedControl::new(&labels, Some(if restrict_mode { 1 } else { 0 }))
        .fit()
        .label(t::enc_protection())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            if s.edit.dc.enc_mode != i {
                s.edit.dc.enc_mode = i;
                s.edit.dc.enc_restrict = false;
                s.edit.dc.error = None;
                set_enc_defaults(&mut s.edit.dc, i == 1);
            }
        })
        .build(k)
        .key("enc-mode");
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let about = if encrypted(s) {
        t::password_dialog_about(&name)
    } else if restrict_mode {
        t::enc_restrict_about().to_string()
    } else {
        t::encrypt_about().to_string()
    };
    let description = el()
        .w_full()
        .min_h(40.0)
        .child(text(about).font(k.ty.ui.lh(k.text_size(20.0))).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0));
    let mut inner = col().w_full().gap(12.0).child(description).child(mode);
    if restrict_mode {
        inner = inner
            .child(Field::new().label(t::enc_owner_password()).control(secure(&st.owner_pw, "doc-owner-pw", t::enc_owner_password(), |s| &mut s.edit.dc.owner_pw, k)).build(k))
            .child(Field::new().label(t::enc_owner_verify()).control(secure(&st.owner_pw2, "doc-owner-pw2", t::enc_owner_verify(), |s| &mut s.edit.dc.owner_pw2, k)).build(k));
    } else {
        inner = inner
            .child(Field::new().label(t::password()).control(secure(&st.pw, "doc-pw", t::password(), |s| &mut s.edit.dc.pw, k)).build(k))
            .child(Field::new().label(t::password_verify()).control(secure(&st.pw2, "doc-pw2", t::password_verify(), |s| &mut s.edit.dc.pw2, k)).build(k))
            .child(
                Checkbox::new(st.enc_restrict)
                    .label(t::enc_restrict_toggle())
                    .on_toggle(|s: &mut App| {
                        s.edit.dc.enc_restrict = !s.edit.dc.enc_restrict;
                        s.edit.dc.error = None;
                    })
                    .build(k)
                    .key("enc-restrict-toggle"),
            );
        if st.enc_restrict {
            inner = inner
                .child(Field::new().label(t::enc_owner_password()).control(secure(&st.owner_pw, "doc-owner-pw", t::enc_owner_password(), |s| &mut s.edit.dc.owner_pw, k)).build(k))
                .child(Field::new().label(t::enc_owner_verify()).control(secure(&st.owner_pw2, "doc-owner-pw2", t::enc_owner_verify(), |s| &mut s.edit.dc.owner_pw2, k)).build(k));
        }
    }
    if restrict_mode || st.enc_restrict {
        let left = col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(6.0)
            .child(perm_box(st, k, "enc-perm-print", t::enc_perm_print(), Perm::Print))
            .child(el().pl(20.0).child(perm_box(st, k, "enc-perm-print-hq", t::enc_perm_print_hq(), Perm::PrintHq)))
            .child(perm_box(st, k, "enc-perm-copy", t::enc_perm_copy(), Perm::Copy))
            .child(perm_box(st, k, "enc-perm-modify", t::enc_perm_modify(), Perm::Modify));
        let right = col()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(6.0)
            .child(perm_box(st, k, "enc-perm-annotate", t::enc_perm_annotate(), Perm::Annotate))
            .child(perm_box(st, k, "enc-perm-fill", t::enc_perm_fill(), Perm::Fill))
            .child(perm_box(st, k, "enc-perm-assemble", t::enc_perm_assemble(), Perm::Assemble))
            .child(perm_box(st, k, "enc-perm-accessibility", t::enc_perm_accessibility(), Perm::Accessibility));
        inner = inner
            .child(text(t::enc_allow_heading()).font(k.ty.small_medium).color(k.c.text_base).pt(2.0))
            .child(row().w_full().gap(12.0).items_start().child(left).child(right));
    }
    if !restrict_mode {
        inner = inner.child(
            Checkbox::new(st.enc_metadata)
                .label(t::enc_encrypt_metadata())
                .on_toggle(|s: &mut App| {
                    s.edit.dc.enc_metadata = !s.edit.dc.enc_metadata;
                    s.edit.dc.error = None;
                })
                .build(k)
                .key("enc-encrypt-metadata"),
        );
    }
    let win_h = if s.viewport[1] > 0.0 { s.viewport[1] } else { crate::WINDOW.1 };
    let fixed_h = (win_h - 320.0).clamp(240.0, 380.0);
    let scroll = col()
        .key("enc-scroll")
        .w_full()
        .h(fixed_h)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .child(inner);
    let mut body = col().w_full().px(16.0).gap(10.0).child(scroll);
    if let Some(e) = &st.error {
        body = body.child(crate::chrome::inline_error("doc-error", e.clone(), k).w_full());
    }
    let mut actions = actions(k);
    // An encrypted file's dialog is Password: a new one, or none.
    if encrypted(s) && !restrict_mode {
        actions = actions.child(Button::new(t::password_remove()).variant(ButtonVariant::Outline).on_press(|s: &mut App, tx: &mut Tx| write_protected(s, None, tx)).build(k).key("decrypt-ok")).child(el().grow(1.0));
    }
    let label: String = if restrict_mode {
        t::enc_restrict_button().to_string()
    } else if encrypted(s) {
        t::password_change().to_string()
    } else {
        t::encrypt_button().to_string()
    };
    let actions = actions
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
        .child(Button::new(label).variant(ButtonVariant::Submit).on_press(encrypt).build(k).key("encrypt-ok"));
    d.child(body).child(actions)
}

// ---- Properties ----

const FIELDS: [(Msg, &str); 4] = [(msg::META_TITLE, "title"), (msg::META_AUTHOR, "author"), (msg::META_SUBJECT, "subject"), (msg::META_KEYWORDS, "keywords")];

fn setup_properties(s: &mut App, tab: PropsTab, strip_checked: bool, section: PropsSection, tx: &mut Tx) {
    let Some(ed) = super::editor(s) else { return };
    let m = edit::get_metadata(&ed.doc, false);
    let v = [m.title.clone(), m.author.clone(), m.subject.clone(), m.keywords.clone()].map(Option::unwrap_or_default);
    let page = s.tab().map(|t| t.view.current_page(s.viewport)).unwrap_or(0);
    {
        let st = &mut s.edit.dc;
        st.props_tab = tab;
        st.strip_metadata = strip_checked;
        st.before = v.clone();
        if strip_checked {
            st.fields_backup = v;
            st.fields = std::array::from_fn(|_| TextEdit::new(""));
        } else {
            st.fields_backup = std::array::from_fn(|_| String::new());
            st.fields = v.map(TextEdit::new);
        }
        st.meta = Some(m);
        st.boxes_page = page;
        st.boxes_edit = TextEdit::new((page + 1).to_string());
        st.attach_removed = None;
        st.attach_error = None;
    }
    refresh_properties(s);
    start_text_stats(s);
    start_props_analysis(s);
    tx.focus_when_shown(if tab == PropsTab::Info { "doc-title" } else { "props-tabs" }, false);
    s.edit.dc.props_scroll = None;
    s.edit.dc.props_scroll_frames = 0;
    if tab == PropsTab::Pages {
        let key = match section {
            PropsSection::Top => None,
            PropsSection::Colour => Some("props-colour"),
            PropsSection::Annotations => Some("props-annots"),
            PropsSection::HiddenText => {
                start_hidden_text(s);
                Some("props-hidden")
            }
        };
        if let Some(key) = key {
            // Defer a follow-up scroll past the first layout and initial worker updates so a
            // newly opened dialog does not leave the target section clipped at the bottom edge.
            s.edit.dc.props_scroll = Some(key);
            s.edit.dc.props_scroll_frames = 2;
            tx.scroll_key_to(key, 0.0);
            tx.wake_after(std::time::Duration::ZERO);
        }
    }
}

fn load_inspector(s: &App) -> Option<reader_ops::inspect::Inspector> {
    let tab = s.tab()?;
    // The preview document shares the engine's parsed PDF: edits (metadata, attachments) are in
    // the overlay, so the inspector sees them at once.
    if let Some(pdf) = tab.doc.as_ref().and_then(|d| d.engine_pdf()) {
        return Some(reader_ops::inspect::Inspector::from_engine(pdf));
    }
    let bytes = crate::files::bytes(&tab.path).ok()?;
    let pw = password(&tab.path);
    reader_ops::inspect::Inspector::open(Arc::new(bytes), pw.as_deref()).ok()
}

fn refresh_properties(s: &mut App) {
    let insp = load_inspector(s);
    let sizes = s.tab().and_then(|t| t.doc.as_ref().map(|d| d.page_sizes())).unwrap_or_default();
    let need_pw = s.tab().is_some_and(|tab| {
        tab.doc.as_ref().is_some_and(|d| d.is_encrypted())
            && crate::files::bytes(&tab.path)
                .ok()
                .is_some_and(|b| reader_ops::inspect::Inspector::open(Arc::new(b), None).is_err())
    });
    let data = insp.as_ref().map(|insp| {
        let summary = insp.summary();
        let security = insp.security();
        let pages: Vec<usize> = (0..insp.page_count()).collect();
        let mut fonts = insp.fonts(&pages);
        fonts.sort_by(|a, b| a.embedded.cmp(&b.embedded).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        let attachments = insp.attachments();
        let mut page_facts = Vec::new();
        for i in 0..insp.page_count() {
            if let Ok(f) = insp.page_facts(i) {
                let size = sizes.get(i).copied().unwrap_or_else(|| {
                    let m = f.media_box;
                    reader_core::Size::new((m[2] - m[0]).abs().max(1.0), (m[3] - m[1]).abs().max(1.0))
                });
                page_facts.push((size, f));
            }
        }
        (summary, security, fonts, attachments, page_facts)
    });
    let st = &mut s.edit.dc;
    st.inspector = insp;
    st.sec_open_password = need_pw;
    if let Some((summary, security, fonts, attachments, page_facts)) = data {
        st.summary = Some(summary);
        st.security = security;
        st.fonts = fonts;
        st.attachments = attachments;
        st.page_facts = page_facts;
    } else {
        st.summary = None;
        st.security = None;
        st.fonts.clear();
        st.attachments.clear();
        st.page_facts.clear();
    }
}

fn refresh_attachments(s: &mut App) {
    let insp = load_inspector(s);
    let attachments = insp.as_ref().map(|i| i.attachments()).unwrap_or_default();
    let st = &mut s.edit.dc;
    st.inspector = insp;
    st.attachments = attachments;
}

fn start_text_stats(s: &mut App) {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    let st = &mut s.edit.dc;
    st.word_stats = None;
    st.stats_job += 1;
    let job = st.stats_job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.stats_cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.stats_rx = Some(rx);
    crate::background::spawn("document-text-stats", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Text);
        let r = reader_ops::inspect::document_text_stats(&doc, &cancel).ok().flatten();
        let _ = tx.send((job, r));
        crate::boot::wake();
    })
    .expect("spawn document text stats");
}

fn start_props_analysis(s: &mut App) {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let pw = password(&path);
    let st = &mut s.edit.dc;
    st.color_inventory = None;
    st.annotation_counts.clear();
    st.props_job += 1;
    let job = st.props_job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.props_cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.props_rx = Some(rx);
    crate::background::spawn("properties-analysis", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Text);
        let (color, annots) = match inspector_from(Some(&doc), &path, pw.as_deref()) {
            Ok(insp) => {
                let color = insp.color_inventory(&cancel).ok().flatten();
                let annots = if cancel.is_cancelled() { Vec::new() } else { insp.annotation_counts() };
                (color, annots)
            }
            Err(_) => (None, Vec::new()),
        };
        let _ = tx.send((job, color, annots));
        crate::boot::wake();
    })
    .expect("spawn properties analysis");
}

fn start_hidden_text(s: &mut App) {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    let st = &mut s.edit.dc;
    st.hidden_rows.clear();
    st.hidden_total = 0;
    st.hidden_state = Load::Loading;
    st.hidden_job += 1;
    let job = st.hidden_job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.hidden_cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.hidden_rx = Some(rx);
    crate::background::spawn("properties-hidden-text", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Text);
        let mut rows = Vec::new();
        let mut total = 0usize;
        let mut err = None;
        for page in 0..doc.page_count() {
            if cancel.is_cancelled() {
                return;
            }
            match doc.hidden_text(page) {
                Ok(groups) => {
                    for (reason, tp) in groups {
                        for l in &tp.lines {
                            total += 1;
                            if rows.len() < MAX_HIDDEN_ROWS {
                                rows.push(HiddenRow { page, reason, text: tp.text_range(l.chars.clone()) });
                            }
                        }
                    }
                }
                Err(e) => {
                    err = Some(e.to_string());
                    break;
                }
            }
        }
        if !cancel.is_cancelled() {
            let _ = tx.send((job, err.map_or(Ok((rows, total)), Err)));
            crate::boot::wake();
        }
    })
    .expect("spawn hidden text scan");
}

fn fields_dirty(st: &State) -> bool {
    st.strip_metadata || FIELDS.iter().enumerate().any(|(i, _)| st.fields[i].text.trim() != st.before[i].trim())
}

fn toggle_strip(s: &mut App) {
    let st = &mut s.edit.dc;
    if st.strip_metadata {
        st.strip_metadata = false;
        let backup = std::mem::take(&mut st.fields_backup);
        st.fields = backup.map(TextEdit::new);
    } else {
        st.strip_metadata = true;
        st.fields_backup = std::array::from_fn(|i| st.fields[i].text.clone());
        st.fields = std::array::from_fn(|_| TextEdit::new(""));
    }
}

fn apply_properties(s: &mut App) {
    if s.edit.dc.strip_metadata {
        let changes: Vec<(String, Option<String>)> = {
            let st = &s.edit.dc;
            let mut changes: Vec<(String, Option<String>)> = Vec::new();
            for (i, (_, key)) in FIELDS.iter().enumerate() {
                let v = st.fields[i].text.trim().to_string();
                if !v.is_empty() {
                    changes.push((key.to_string(), Some(v)));
                }
            }
            changes
        };
        let applied = super::apply(s, Op::SetMetadata { changes, clear: true, strip_xmp: true }).is_some();
        if applied {
            close(s);
            s.edit.dc.hint = Some(Hint { text: t::props_metadata_removed().to_string(), at: Instant::now() });
        }
        return;
    }
    let mut changes: Vec<(String, Option<String>)> = {
        let st = &s.edit.dc;
        let mut changes: Vec<(String, Option<String>)> = Vec::new();
        for (i, (_, key)) in FIELDS.iter().enumerate() {
            let v = st.fields[i].text.trim().to_string();
            if v != st.before[i] {
                changes.push((key.to_string(), (!v.is_empty()).then_some(v)));
            }
        }
        changes
    };
    if !changes.is_empty() {
        changes.push(("modification_date".into(), Some("now".into())));
        super::apply(s, Op::SetMetadata { changes, clear: false, strip_xmp: false });
    }
    close(s);
}

/// An ISO 8601 date's day as people read it: "1 May 2024" (in the current language).
pub(crate) fn day_text(iso: &str) -> String {
    let months = [t::month_1(), t::month_2(), t::month_3(), t::month_4(), t::month_5(), t::month_6(), t::month_7(), t::month_8(), t::month_9(), t::month_10(), t::month_11(), t::month_12()];
    let date = iso.split_once('T').map_or(iso, |(d, _)| d);
    let parts: Vec<&str> = date.split('-').collect();
    let (Some(y), Some(m), Some(d)) = (parts.first(), parts.get(1).and_then(|m| m.parse::<usize>().ok()), parts.get(2).and_then(|d| d.parse::<u32>().ok())) else { return iso.into() };
    t::date(d, months.get(m.wrapping_sub(1)).unwrap_or(&"?"), y)
}

/// An ISO 8601 date as people read it: "1 May 2024, 12:00 UTC" (in the current language).
fn date_text(iso: &str) -> String {
    let (_, time) = iso.split_once('T').unwrap_or((iso, ""));
    let date = day_text(iso);
    if date == iso {
        return date;
    }
    let clock = time.get(..5).and_then(|hm| Some((hm.get(..2)?.parse::<u32>().ok()?, hm.get(3..)?.parse::<u32>().ok()?)));
    let Some((h, min)) = clock else { return date };
    let zone = &time[time.find(['Z', '+', '-']).unwrap_or(time.len())..];
    let zone = if zone == "Z" { " UTC".to_string() } else if zone.is_empty() { String::new() } else { format!(" {zone}") };
    t::date_time(date, format_args!("{}{zone}", reader_i18n::time(h, min)))
}

fn count_text(n: u64) -> String {
    reader_i18n::decimal(n as f64, 0)
}

fn yesno(on: bool) -> String {
    if on { t::meta_yes().to_string() } else { t::meta_no().to_string() }
}

const FACT_LABEL_W: f32 = 120.0;

fn fact_row(k: &Kit, label: &str, value: &str, faint: bool) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .child(
            text(label.to_string())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .w(FACT_LABEL_W)
                .wrap_anywhere(),
        )
        .child(
            text(value.to_string())
                .font(k.ty.small.features(crate::chrome::TNUM))
                .color(if faint { k.c.text_muted } else { k.c.text_base })
                .wrap_anywhere()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn open_encrypt_from_props(s: &mut App, tx: &mut Tx) {
    open(s, Which::Encrypt, tx);
}

fn info_tab(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    let c = &k.c;
    let mut body = col().w_full().gap(10.0);
    for (i, (label, key)) in FIELDS.iter().enumerate() {
        let pick: fn(&mut App) -> &mut TextEdit = match i {
            0 => |s| &mut s.edit.dc.fields[0],
            1 => |s| &mut s.edit.dc.fields[1],
            2 => |s| &mut s.edit.dc.fields[2],
            _ => |s| &mut s.edit.dc.fields[3],
        };
        let input = TextInput::new(&st.fields[i])
            .label(label.text())
            .width(None)
            .on_edit(pick)
            .on_submit(|s: &mut App, _tx: &mut Tx| apply_properties(s))
            .build(k)
            .key(format!("doc-{key}"));
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(text(label.text()).font(k.ty.small).color(c.text_muted).w(FACT_LABEL_W).wrap_anywhere())
                .child(input.grow(1.0).min_w(0.0)),
        );
    }
    let strip = Checkbox::new(st.strip_metadata)
        .label(t::props_strip_metadata())
        .on_toggle(toggle_strip)
        .build(k)
        .key("props-strip");
    body = body.child(
        col()
            .w_full()
            .gap(2.0)
            .child(strip)
            .child(text(t::props_strip_metadata_note()).font(k.ty.small).color(c.text_muted).wrap().w_full().pl(24.0)),
    );
    // What the file says about itself, not edited here.
    let m = st.meta.clone().unwrap_or_default();
    let tab = s.tab();
    let mut facts: Vec<(&'static str, String, bool)> = Vec::new();
    if let Some(v) = m.creator.filter(|v| !v.is_empty()) {
        facts.push((t::meta_application(), v, false));
    }
    if let Some(v) = m.producer.filter(|v| !v.is_empty()) {
        facts.push((t::meta_producer(), v, false));
    }
    if let Some(v) = m.creation_date {
        facts.push((t::meta_created(), date_text(&v), false));
    }
    if let Some(v) = m.modification_date {
        facts.push((t::meta_modified(), date_text(&v), false));
    }
    if let Some(doc) = tab.and_then(|t| t.doc.as_ref()) {
        facts.push((t::pages(), count_text(doc.page_count() as u64), false));
        facts.push((t::meta_pdf_version(), doc.info().pdf_version, false));
    }
    let summary = st.summary.as_ref();
    let size = summary
        .map(|s| s.file_size)
        .or_else(|| tab.and_then(|t| std::fs::metadata(&t.path).ok()).map(|m| m.len()));
    if let Some(sz) = size {
        facts.push((t::meta_size(), size_text(sz), false));
    }
    match st.word_stats {
        Some((words, chars)) => {
            facts.push((t::meta_words(), count_text(words as u64), false));
            facts.push((t::meta_characters(), count_text(chars as u64), false));
        }
        None => {
            facts.push((t::meta_words(), t::meta_counting().to_string(), true));
            facts.push((t::meta_characters(), t::meta_counting().to_string(), true));
        }
    }
    if let Some(summary) = summary {
        if let Some(lang) = summary.lang.as_deref().filter(|l| !l.is_empty()) {
            facts.push((t::meta_language(), lang.to_string(), false));
        }
        facts.push((t::meta_fast_web_view(), yesno(summary.linearized), false));
    } else {
        facts.push((t::meta_fast_web_view(), t::meta_no().to_string(), false));
    }
    let mut grid = col().w_full().gap(4.0).pt(4.0).key("doc-facts");
    for (label, value, faint) in facts {
        grid = grid.child(fact_row(k, label, &value, faint));
    }
    let (standards_text, standards_faint) = match super::accessibility::cached_report(s) {
        Some(rep) => {
            let claim_label = rep.claims.pdfua.clone().or_else(|| {
                rep.claims.pdfa.as_deref().map(|a| {
                    if a.starts_with("PDF/A") {
                        a.to_string()
                    } else {
                        format!("PDF/A-{a}")
                    }
                })
            });
            let claim = claim_label
                .as_deref()
                .map(t::a11y_claimed)
                .unwrap_or_else(|| t::props_standards_none_claimed().to_string());
            let tagged = if rep.tagged_marked && rep.has_struct_tree {
                t::props_standards_tagged()
            } else {
                t::props_standards_not_tagged()
            };
            let summary = if rep.fail_count > 0 {
                t::props_standards_summary_fails(rep.fail_count as u64, &claim, tagged)
            } else {
                t::props_standards_summary_pass(&claim, tagged, rep.pass_count)
            };
            (summary, false)
        }
        None => (t::a11y_checking().to_string(), true),
    };
    grid = grid.child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(text(t::props_standards()).font(k.ty.small).color(c.text_muted).w(FACT_LABEL_W).wrap_anywhere())
            .child(
                text(standards_text)
                    .font(k.ty.small.features(crate::chrome::TNUM))
                    .color(if standards_faint { c.text_muted } else { c.text_base })
                    .wrap_anywhere()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                Button::new(t::props_standards_check())
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        close(s);
                        super::accessibility::open(s, super::accessibility::Pane::Findings, tx);
                    })
                    .build(k)
                    .key("props-standards-check"),
            ),
    );
    body.child(grid)
}

fn props_body_h(s: &App) -> f32 {
    let win_h = if s.viewport[1] > 0.0 { s.viewport[1] } else { crate::WINDOW.1 };
    (win_h - 240.0).clamp(240.0, 430.0)
}

fn security_tab(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    let c = &k.c;
    match &st.security {
        None => col()
            .w_full()
            .h_full()
            .gap(12.0)
            .items_center()
            .justify_center()
            .child(
                el()
                    .size(44.0, 44.0)
                    .radius(12.0)
                    .fill(c.layer_02)
                    .center()
                    .child(rune::icon(&crate::tools::LOCK_OPEN, 22.0).color(c.icon_base)),
            )
            .child(text(t::sec_not_protected()).font(k.ty.ui_medium).color(c.text_base).align(rune::Align::Center))
            .child(text(t::sec_not_protected_about()).font(k.ty.small).color(c.text_muted).wrap().align(rune::Align::Center).max_w(360.0))
            .child(el().pt(12.0).child(
                Button::new(t::encrypt())
                    .variant(ButtonVariant::Outline)
                    .on_press(open_encrypt_from_props)
                    .build(k)
                    .key("props-encrypt"),
            )),
        Some(sec) => {
            let mut facts = col().w_full().gap(4.0).key("sec-facts");
            for (label, value) in [
                (t::sec_encryption(), sec.method.clone()),
                (t::sec_password_to_open(), yesno(st.sec_open_password)),
                (t::sec_encrypted_metadata(), yesno(sec.encrypt_metadata)),
            ] {
                facts = facts.child(fact_row(k, label, &value, false));
            }
            let mut list = col().w_full().gap(6.0).key("sec-perms");
            for (allowed, label) in [
                (sec.permissions.print, t::enc_perm_print()),
                (sec.permissions.print_high_quality, t::enc_perm_print_hq()),
                (sec.permissions.copy, t::enc_perm_copy()),
                (sec.permissions.modify, t::enc_perm_modify()),
                (sec.permissions.annotate, t::enc_perm_annotate()),
                (sec.permissions.fill_forms, t::enc_perm_fill()),
                (sec.permissions.assemble, t::enc_perm_assemble()),
                (sec.permissions.accessibility, t::enc_perm_accessibility()),
            ] {
                list = list.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            rune::icon(if allowed { &ic::CHECK_SMALL } else { &ic::MINUS }, 14.0)
                                .color(if allowed { c.text_base } else { c.text_faint }),
                        )
                        .child(text(label).font(k.ty.small).color(if allowed { c.text_base } else { c.text_muted }).wrap_anywhere().grow(1.0).min_w(0.0)),
                );
            }
            col()
                .w_full()
                .gap(10.0)
                .child(facts)
                .child(text(t::sec_what_people_can_do()).font(k.ty.small_medium).color(c.text_base).pt(4.0))
                .child(list)
                .child(text(t::sec_honour_note()).font(k.ty.small).color(c.text_muted).wrap().w_full())
                .child(
                    row()
                        .w_full()
                        .pt(2.0)
                        .child(
                            Button::new(t::sec_change_protection())
                                .variant(ButtonVariant::Outline)
                                .on_press(open_encrypt_from_props)
                                .build(k)
                                .key("props-change-protection"),
                        ),
                )
        }
    }
}

fn page_ranges(pages: &[usize]) -> String {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            i += 1;
            end = sorted[i];
        }
        if start == end {
            parts.push(start.to_string());
        } else {
            parts.push(format!("{start}–{end}"));
        }
        i += 1;
    }
    parts.join(", ")
}

fn fonts_tab(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    let total = st.fonts.len();
    let unembedded = st.fonts.iter().filter(|f| !f.embedded).count();
    let summary = if unembedded > 0 {
        t::fonts_summary_unembedded(total as u64, unembedded as u64)
    } else {
        t::fonts_summary(total as u64)
    };
    let mut body = col()
        .w_full()
        .gap(8.0)
        .child(text(summary).font(k.ty.small.features(crate::chrome::TNUM)).color(k.c.text_muted).w_full().wrap_anywhere());
    if st.fonts.is_empty() {
        // DESIGN.md read-only empty state exception: the Fonts tab is an inspector report, not a
        // document being edited, so its empty state is title plus one line rather than a drop zone.
        body = body.child(
            col()
                .w_full()
                .pt(16.0)
                .gap(4.0)
                .items_center()
                .child(text(t::fonts_empty_title()).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(t::fonts_empty_about()).font(k.ty.small).color(k.c.text_muted).wrap().align(rune::Align::Center).w_full()),
        );
        return body;
    }
    let small = k.ty.small;
    let muted = k.c.text_muted;
    let warning = if k.dark { k.c.warning.fg } else { rune::Color::srgb(0x92400e) };
    let mut list = col().w_full().gap(2.0);
    for (i, f) in st.fonts.iter().enumerate() {
        let name = f.name.clone();
        let kind = f.kind.clone();
        let encoding = f.encoding.clone();
        let (status, status_color) = if !f.embedded {
            (t::fonts_not_embedded().to_string(), warning)
        } else if f.subset {
            (t::fonts_embedded_subset().to_string(), muted)
        } else {
            (t::fonts_embedded().to_string(), muted)
        };
        let pages = page_ranges(&f.pages);
        let pages_label = if f.pages.len() == 1 {
            t::fonts_page(f.pages[0] as u64)
        } else if f.pages.is_empty() {
            String::new()
        } else {
            t::fonts_pages(pages)
        };
        let row_name = name.clone();
        let mut item = ListRow::new(name)
            .key(format!("font-row-{i}"))
            .control_size(ControlSize::Small)
            .title_with(move |font, ink| {
                let status_start = kind.len() + " · ".len();
                let status_end = status_start + status.len();
                let mut desc_str = format!("{kind} · {status}");
                if let Some(encoding) = encoding.filter(|e| !e.is_empty()) {
                    desc_str.push_str(" · ");
                    desc_str.push_str(&encoding);
                }
                let desc = if status_color != muted {
                    rune::rich(desc_str, vec![rune::Span::new(status_start, status_end).color(status_color)])
                } else {
                    text(desc_str)
                };
                col()
                    .w_full()
                    .gap(1.0)
                    .min_w(0.0)
                    .child(text(row_name).font(font).color(ink).truncate_middle().w_full())
                    .child(desc.font(small).color(muted).truncate().w_full().min_w(0.0))
            });
        if !pages_label.is_empty() {
            item = item.trailing_accessory(
                text(pages_label.clone())
                    .font(small.features(crate::chrome::TNUM))
                    .color(muted)
                    .max_w(150.0)
                    .truncate()
                    .align(rune::Align::End)
                    .help_when_truncated(pages_label),
            );
        }
        list = list.child(item.build(k));
    }
    body.child(list)
}

fn attachment_meta(att: &reader_ops::inspect::Attachment) -> String {
    if let Some(page) = att.page {
        return t::attach_on_page(page as u64);
    }
    let mut parts = Vec::new();
    if let Some(mime) = att.mime.as_deref().filter(|m| !m.is_empty()) {
        parts.push(mime.to_string());
    }
    if let Some(size) = att.size {
        parts.push(size_text(size));
    }
    if let Some(date) = att.modified.as_deref().or(att.created.as_deref()) {
        parts.push(t::attach_added_date(date_text(date)));
    }
    parts.join(" · ")
}

fn add_attachment(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::attach_add().into(), ..Default::default() };
    crate::files::ask_open(tx, options, |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| {
        let mut any = false;
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            match crate::files::read(&path) {
                Ok(bytes) => {
                    let spec = edit::attachments::AttachmentSpec { name: name.clone(), bytes: Arc::new(bytes), ..Default::default() };
                    if super::apply(s, Op::AddAttachment { spec }).is_some() {
                        any = true;
                        s.edit.dc.attach_error = None;
                        s.edit.dc.attach_removed = None;
                    } else {
                        s.edit.dc.attach_error = Some(t::attach_add_failed(&name));
                    }
                }
                Err(_) => s.edit.dc.attach_error = Some(t::attach_add_failed(&name)),
            }
        }
        if any {
            refresh_attachments(s);
        }
    });
}

fn remove_attachment(s: &mut App, name: String) {
    if super::apply(s, Op::RemoveAttachment { name: name.clone() }).is_some() {
        s.edit.dc.attach_error = None;
        s.edit.dc.attach_removed = Some(name);
        refresh_attachments(s);
    }
}

fn undo_attachment(s: &mut App) {
    super::undo(s);
    refresh_attachments(s);
    s.edit.dc.attach_removed = None;
    s.edit.dc.attach_error = None;
}

fn save_attachment(s: &mut App, idx: usize, name: String, tx: &mut Tx) {
    let bytes = match s.edit.dc.inspector.as_ref().map(|i| i.attachment_bytes(idx)) {
        Some(Ok(bytes)) => bytes,
        _ => {
            s.edit.dc.attach_error = Some(t::attach_save_failed(&name));
            return;
        }
    };
    let options = FileDialogOptions { title: t::attach_save().into(), file_name: Some(name.clone()), ..Default::default() };
    let hint_name = name.clone();
    let err_name = name;
    crate::files::ask_save(tx, options, move |_s: &mut App, target, _tx| {
        let hint_name = hint_name.clone();
        let err_name = err_name.clone();
        crate::files::write_target(&target, bytes, move |s: &mut App, result| match result {
            Ok(()) => {
                s.edit.dc.attach_error = None;
                s.edit.dc.hint = Some(Hint { text: t::attach_saved_hint(&hint_name), at: Instant::now() });
            }
            Err(_) => s.edit.dc.attach_error = Some(t::attach_save_failed(&err_name)),
        });
    });
}

fn attachments_tab(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    if st.attachments.is_empty() {
        return col()
            .w_full()
            .h_full()
            .gap(12.0)
            .items_center()
            .justify_center()
            .child(
                el()
                    .size(44.0, 44.0)
                    .radius(12.0)
                    .fill(k.c.layer_02)
                    .center()
                    .child(rune::icon(&crate::tools::PAPERCLIP, 22.0).color(k.c.icon_base)),
            )
            .child(text(t::attach_empty_title()).font(k.ty.ui_medium).color(k.c.text_base).align(rune::Align::Center))
            .child(text(t::attach_empty_about()).font(k.ty.small).color(k.c.text_muted).wrap().align(rune::Align::Center).max_w(360.0))
            .child(el().pt(12.0).child(
                Button::new(t::attach_add())
                    .variant(ButtonVariant::Outline)
                    .on_press(add_attachment)
                    .build(k)
                    .key("attach-add-empty"),
            ));
    }
    let mut list = col().w_full().gap(2.0);
    for (i, att) in st.attachments.iter().enumerate() {
        let idx = att.index;
        let filename = att.filename.clone();
        let meta = attachment_meta(att);
        let save_name = filename.clone();
        let save = IconButton::new(&ic::DOWNLOAD)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .help(t::attach_save())
            .label(t::attach_save())
            .on_press(move |s: &mut App, tx: &mut Tx| save_attachment(s, idx, save_name.clone(), tx))
            .build(k)
            .key(format!("attach-save-{i}"));
        let remove_name = filename.clone();
        let remove = IconButton::new(&ic::TRASH)
            .variant(IconButtonVariant::GhostDanger)
            .control_size(ControlSize::Small)
            .help(t::attach_remove())
            .label(t::attach_remove())
            .on_press(move |s: &mut App| remove_attachment(s, remove_name.clone()))
            .build(k)
            .key(format!("attach-remove-{i}"));
        let title = filename.clone();
        list = list.child(
            ListRow::new(filename)
                .key(format!("attach-row-{i}"))
                .control_size(ControlSize::Small)
                .leading(rune::icon(&ic::FILE_DOCUMENT, 16.0).color(k.c.icon_muted))
                .title_with(move |font, ink| text(title).font(font).color(ink).truncate_middle().w_full())
                .description(meta)
                .trailing(save)
                .trailing(remove)
                .build(k),
        );
    }
    list
}

const UNITS: [&str; 3] = ["mm", "in", "pt"];

fn unit_digits(unit: usize) -> usize {
    match unit {
        0 => 0,
        1 => 2,
        _ => 1,
    }
}

fn unit_value(pt: f64, unit: usize) -> String {
    let v = match unit {
        0 => pt * 25.4 / 72.0,
        1 => pt / 72.0,
        _ => pt,
    };
    reader_i18n::decimal(v, unit_digits(unit))
}

fn orientation(w: f64, h: f64) -> &'static str {
    if (w - h).abs() < 0.5 {
        t::boxes_square()
    } else if w > h {
        t::boxes_landscape()
    } else {
        t::boxes_portrait()
    }
}

fn paper_name(w: f64, h: f64) -> Option<&'static str> {
    let (a, b) = if w <= h { (w, h) } else { (h, w) };
    let near = |x: f64, y: f64| (x - y).abs() <= 2.0;
    if near(a, 595.28) && near(b, 841.89) {
        Some("A4")
    } else if near(a, 841.89) && near(b, 1190.55) {
        Some("A3")
    } else if near(a, 419.53) && near(b, 595.28) {
        Some("A5")
    } else {
        None
    }
}

fn format_box(b: [f32; 4], unit: usize, _k: &Kit) -> String {
    let (w, h) = ((b[2] - b[0]) as f64, (b[3] - b[1]) as f64);
    let (x, y) = (b[0] as f64, b[1] as f64);
    format!(
        "{} × {} {} · {}",
        unit_value(w, unit),
        unit_value(h, unit),
        UNITS[unit],
        t::boxes_at(unit_value(x, unit), unit_value(y, unit))
    )
}

fn set_boxes_page(s: &mut App, page: usize) {
    let total = s.tab().and_then(|t| t.doc.as_ref()).map_or(s.edit.dc.page_facts.len(), |d| d.page_count());
    let page = page.min(total.saturating_sub(1));
    let st = &mut s.edit.dc;
    st.boxes_page = page;
    st.boxes_edit = TextEdit::new((page + 1).to_string());
}

fn step_boxes_page(s: &mut App, delta: isize) {
    let cur = s.edit.dc.boxes_page;
    let next = if delta < 0 { cur.saturating_sub(delta.unsigned_abs()) } else { cur.saturating_add(delta as usize) };
    set_boxes_page(s, next);
}

fn size_groups(facts: &[(reader_core::Size, reader_ops::inspect::PageFacts)]) -> Vec<(usize, usize, reader_core::Size, &'static str)> {
    let mut out: Vec<(usize, usize, reader_core::Size, &'static str)> = Vec::new();
    for (i, (sz, _)) in facts.iter().enumerate() {
        let orient = orientation(sz.w as f64, sz.h as f64);
        if let Some(last) = out.last_mut()
            && last.3 == orient
            && (last.2.w - sz.w).abs() < 0.5
            && (last.2.h - sz.h).abs() < 0.5
        {
            last.1 = i;
            continue;
        }
        out.push((i, i, *sz, orient));
    }
    out
}

fn open_greyscale_from_props(s: &mut App, tx: &mut Tx) {
    close(s);
    crate::edit::greyscale::open(s, tx);
}

const COLOUR_SPACE_W: f32 = 128.0;
const COLOUR_USED_W: f32 = 192.0;

fn props_colour_section(st: &State, k: &Kit) -> El {
    let c = &k.c;
    let mut section = col().key("props-colour").w_full().gap(6.0).pt(8.0);
    let mut heading = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(t::props_colour_heading()).font(k.ty.small_medium).color(c.text_base).grow(1.0).min_w(0.0).truncate());
    if st.color_inventory.as_ref().is_some_and(|i| i.has_non_gray) {
        heading = heading.child(
            Button::new(t::props_colour_convert())
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(open_greyscale_from_props)
                .build(k)
                .key("props-colour-convert"),
        );
    }
    section = section.child(heading);
    match &st.color_inventory {
        None => {
            section = section.child(text(t::props_colour_none()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere().key("props-colour-none"));
        }
        Some(inv) => {
            let num = k.ty.small.features(crate::chrome::TNUM);
            let mut table = col().w_full().gap(4.0).key("props-colour-table");
            table = table.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .child(text(t::props_colour_col_space()).font(k.ty.small).color(c.text_muted).w(COLOUR_SPACE_W).truncate())
                    .child(text(t::props_colour_col_pages()).font(k.ty.small).color(c.text_muted).grow(1.0).min_w(48.0).align(rune::Align::End).truncate())
                    .child(text(t::props_colour_col_used()).font(k.ty.small).color(c.text_muted).w(COLOUR_USED_W).align(rune::Align::End).truncate()),
            );
            for (i, e) in inv.entries.iter().enumerate() {
                let mut space = col()
                    .w(COLOUR_SPACE_W)
                    .min_w(0.0)
                    .shrink()
                    .gap(1.0)
                    .child(text(e.family.clone()).font(k.ty.small).color(c.text_base).w_full().truncate());
                if let Some(detail) = e.detail.as_deref().filter(|d| !d.is_empty()) {
                    space = space.child(text(detail.to_string()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere());
                }
                let mut used: Vec<String> = Vec::new();
                if e.image_count > 0 {
                    used.push(t::props_colour_images(e.image_count as u64));
                }
                if e.used_for_text_or_vector {
                    used.push(t::props_colour_text_drawings().to_string());
                }
                let used_text = if used.is_empty() { t::props_colour_none().to_string() } else { used.join(", ") };
                let pages_str = page_ranges(&e.pages);
                table = table.child(
                    row()
                        .key(format!("props-colour-row-{i}"))
                        .w_full()
                        .gap(12.0)
                        .items_start()
                        .child(space)
                        .child(text(pages_str.clone()).font(num).color(c.text_muted).grow(1.0).min_w(48.0).align(rune::Align::End).truncate().help_when_truncated(pages_str))
                        .child(text(used_text).font(k.ty.small).color(c.text_muted).w(COLOUR_USED_W).shrink().min_w(0.0).align(rune::Align::End).wrap_anywhere()),
                );
            }
            section = section.child(table);
            let (intent, faint) = match inv.output_intent.as_deref().filter(|v| !v.trim().is_empty()) {
                Some(v) => (v.to_string(), false),
                None => (t::props_colour_none().to_string(), true),
            };
            section = section.child(fact_row(k, t::props_colour_output_intent(), &intent, faint));
        }
    }
    section
}

const ANNOT_TYPE_W: f32 = 148.0;
const ANNOT_COUNT_W: f32 = 64.0;

fn props_annots_section(st: &State, k: &Kit) -> El {
    let c = &k.c;
    let mut section = col()
        .key("props-annots")
        .w_full()
        .gap(6.0)
        .pt(8.0)
        .child(text(t::props_annots_heading()).font(k.ty.small_medium).color(c.text_base).w_full().wrap_anywhere());
    if st.annotation_counts.is_empty() {
        section = section.child(text(t::props_annots_empty()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere().key("props-annots-empty"));
    } else {
        let num = k.ty.small.features(crate::chrome::TNUM);
        let mut table = col().w_full().gap(4.0).key("props-annots-table");
        table = table.child(
            row()
                .w_full()
                .gap(12.0)
                .child(text(t::props_annots_col_type()).font(k.ty.small).color(c.text_muted).w(ANNOT_TYPE_W).truncate())
                .child(text(t::props_annots_col_count()).font(k.ty.small).color(c.text_muted).w(ANNOT_COUNT_W).align(rune::Align::End).truncate())
                .child(text(t::props_colour_col_pages()).font(k.ty.small).color(c.text_muted).grow(1.0).min_w(48.0).align(rune::Align::End).truncate()),
        );
        for (i, a) in st.annotation_counts.iter().enumerate() {
            let pages_str = page_ranges(&a.pages);
            table = table.child(
                row()
                    .key(format!("props-annots-row-{i}"))
                    .w_full()
                    .gap(12.0)
                    .center_y()
                    .child(text(a.subtype.clone()).font(k.ty.small).color(c.text_base).w(ANNOT_TYPE_W).truncate().help_when_truncated(a.subtype.clone()))
                    .child(text(count_text(a.count as u64)).font(num).color(c.text_base).w(ANNOT_COUNT_W).align(rune::Align::End).truncate())
                    .child(text(pages_str.clone()).font(num).color(c.text_muted).grow(1.0).min_w(48.0).align(rune::Align::End).truncate().help_when_truncated(pages_str)),
            );
        }
        section = section.child(table);
    }
    section
}

const HIDDEN_PAGE_W: f32 = 44.0;
const HIDDEN_REASON_W: f32 = 96.0;

fn jump_to_hidden_page(s: &mut App, page: usize) {
    let total = s.tab().and_then(|t| t.doc.as_ref().map(|d| d.page_count())).unwrap_or(0);
    if total == 0 {
        return;
    }
    let page = page.min(total.saturating_sub(1));
    close(s);
    crate::nav::jump(s, |s| s.go_to_page(page, None));
}

fn hidden_reason_label(reason: reader_core::HiddenBy) -> &'static str {
    match reason {
        reader_core::HiddenBy::Clip => t::props_hidden_clipped(),
        reader_core::HiddenBy::Fill => t::props_hidden_painted_over(),
        reader_core::HiddenBy::Layer => t::props_hidden_layer_off(),
        reader_core::HiddenBy::RenderMode => t::props_hidden_invisible(),
    }
}

fn props_hidden_section(st: &State, k: &Kit) -> El {
    let c = &k.c;
    let mut section = col().key("props-hidden").w_full().gap(6.0).pt(8.0).pb(8.0);
    let mut heading = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(t::props_hidden_heading()).font(k.ty.small_medium).color(c.text_base).grow(1.0).min_w(0.0).truncate());
    if matches!(st.hidden_state, Load::Idle | Load::Failed) {
        heading = heading.child(
            Button::new(t::props_hidden_check())
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(start_hidden_text)
                .build(k)
                .key("props-hidden-check"),
        );
    }
    section = section.child(heading);
    match st.hidden_state {
        Load::Idle => {
            section = section.child(text(t::props_hidden_about()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere().key("props-hidden-about"));
        }
        Load::Loading => {
            section = section.child(text(t::size_reading()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere().key("props-hidden-loading"));
        }
        Load::Failed => {
            section = section.child(text(t::props_hidden_failed()).font(k.ty.small).color(c.danger.fg).w_full().wrap_anywhere().key("props-hidden-failed"));
        }
        Load::Ready if st.hidden_rows.is_empty() => {
            section = section.child(text(t::props_hidden_empty()).font(k.ty.small).color(c.text_muted).w_full().wrap_anywhere().key("props-hidden-empty"));
        }
        Load::Ready => {
            if st.hidden_total > st.hidden_rows.len() {
                section = section.child(
                    text(t::props_hidden_more(st.hidden_rows.len() as u64, st.hidden_total as u64))
                        .font(k.ty.small)
                        .color(c.text_muted)
                        .w_full()
                        .wrap_anywhere()
                        .key("props-hidden-more"),
                );
            }
            let num = k.ty.small.features(crate::chrome::TNUM);
            let mut table = col().w_full().gap(4.0).key("props-hidden-table");
            table = table.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(text(t::props_hidden_col_page()).font(k.ty.small).color(c.text_muted).w(HIDDEN_PAGE_W).truncate())
                    .child(text(t::props_hidden_col_reason()).font(k.ty.small).color(c.text_muted).w(HIDDEN_REASON_W).truncate())
                    .child(text(t::props_hidden_col_text()).font(k.ty.small).color(c.text_muted).grow(1.0).min_w(0.0).truncate()),
            );
            for (i, r) in st.hidden_rows.iter().enumerate() {
                let page = r.page;
                let reason = hidden_reason_label(r.reason);
                table = table.child(
                    row()
                        .key(format!("props-hidden-row-{i}"))
                        .w_full()
                        .gap(8.0)
                        .py(2.0)
                        .radius(4.0)
                        .center_y()
                        .focusable(true)
                        .press_on_return()
                        .focus_ring(2.0, 1.0, c.border_focus)
                        .hover_fill(c.hover)
                        .on_press(move |s: &mut App| jump_to_hidden_page(s, page))
                        .child(text((page + 1).to_string()).font(num).color(c.text_muted).w(HIDDEN_PAGE_W).truncate())
                        .child(text(reason).font(k.ty.small).color(c.text_muted).w(HIDDEN_REASON_W).truncate().help_when_truncated(reason))
                        .child(text(r.text.clone()).font(k.ty.small).color(c.text_base).grow(1.0).min_w(0.0).truncate().help_when_truncated(r.text.clone())),
                );
            }
            section = section.child(table);
        }
    }
    section
}

fn boxes_tab(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    let c = &k.c;
    let total = s.tab().and_then(|t| t.doc.as_ref()).map_or(st.page_facts.len(), |d| d.page_count());
    let page = st.boxes_page.min(total.saturating_sub(1));
    let page_field = TextInput::new(&st.boxes_edit)
        .label(t::boxes_page())
        .text_style(k.ty.ui.features(crate::chrome::TNUM))
        .width(Some(56.0))
        .height(28.0)
        .on_edit(|s: &mut App| &mut s.edit.dc.boxes_edit)
        .on_change(|s: &mut App, _tx: &mut Tx| {
            let total = s.tab().and_then(|t| t.doc.as_ref()).map_or(s.edit.dc.page_facts.len(), |d| d.page_count());
            if let Ok(n) = s.edit.dc.boxes_edit.text.trim().parse::<usize>()
                && n >= 1
                && n <= total
            {
                s.edit.dc.boxes_page = n - 1;
            }
        })
        .build(k)
        .key("boxes-page");
    let prev = IconButton::new(&ic::CHEVRON_LEFT)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(t::boxes_prev_page())
        .label(t::boxes_prev_page())
        .on_press(|s: &mut App| step_boxes_page(s, -1))
        .build(k)
        .key("boxes-prev")
        .preserve_focus_on_press(true);
    let next = IconButton::new(&ic::CHEVRON_RIGHT)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(t::boxes_next_page())
        .label(t::boxes_next_page())
        .on_press(|s: &mut App| step_boxes_page(s, 1))
        .build(k)
        .key("boxes-next")
        .preserve_focus_on_press(true);
    let unit_labels = ["mm", "in", "pt"];
    let units = SegmentedControl::new(&unit_labels, Some(st.boxes_unit.min(2)))
        .fit()
        .on_pick(|s: &mut App, i, _tx: &mut Tx| s.edit.dc.boxes_unit = i.min(2))
        .build(k)
        .key("boxes-units");
    let header = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(t::boxes_page()).font(k.ty.small).color(c.text_muted))
        .child(page_field)
        .child(text(t::boxes_of(total as u64)).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_muted))
        .child(prev)
        .child(next)
        .child(el().grow(1.0))
        .child(units);
    let mut body = col().w_full().gap(6.0).child(header);
    if let Some((size, f)) = st.page_facts.get(page) {
        let unit = st.boxes_unit.min(2);
        let (w, h) = (size.w as f64, size.h as f64);
        let orient = orientation(w, h);
        let size_line = match paper_name(w, h) {
            Some(p) => format!("{} × {} {} ({p})", unit_value(w, unit), unit_value(h, unit), UNITS[unit]),
            None => format!("{} × {} {}", unit_value(w, unit), unit_value(h, unit), UNITS[unit]),
        };
        let colour_summary = st
            .color_inventory
            .as_ref()
            .and_then(|inv| inv.per_page_summary.get(page))
            .filter(|v| !v.is_empty())
            .map(|v| v.join(", "));
        let has_colour = colour_summary.is_some();
        let colour_text = colour_summary.unwrap_or_else(|| t::props_colour_none().to_string());
        let page_annots = f.annotations;
        let annot_text = if page_annots == 0 { t::props_colour_none().to_string() } else { count_text(page_annots as u64) };
        let mut facts = col().w_full().gap(4.0).key("boxes-facts");
        facts = facts
            .child(fact_row(k, t::boxes_size(), &size_line, false))
            .child(fact_row(k, t::boxes_orientation(), orient, false))
            .child(fact_row(k, t::boxes_rotation(), &format!("{}°", f.rotation), false))
            .child(fact_row(k, t::props_colour_label(), &colour_text, !has_colour))
            .child(fact_row(k, t::props_annots_label(), &annot_text, page_annots == 0));
        body = body.child(facts);
        let mut table = col().w_full().gap(4.0).key("boxes-table");
        for (label, b) in [
            (t::boxes_media(), Some(f.media_box)),
            (t::boxes_crop(), Some(f.crop_box)),
            (t::boxes_trim(), f.trim_box),
            (t::boxes_bleed(), f.bleed_box),
            (t::boxes_art(), f.art_box),
        ] {
            let (value, faint) = match b {
                Some(b) => (format_box(b, unit, k), false),
                None => (t::boxes_same_as_crop().to_string(), true),
            };
            table = table.child(fact_row(k, label, &value, faint));
        }
        body = body.child(table);
    }
    body = body.child(text(t::boxes_sizes_heading()).font(k.ty.small_medium).color(c.text_base).pt(8.0));
    let mut sizes = col().w_full().gap(2.0).key("boxes-sizes");
    for (start, end, sz, orient) in size_groups(&st.page_facts) {
        let desc = match paper_name(sz.w as f64, sz.h as f64) {
            Some(p) => format!("{p} {orient}"),
            None => orient.to_string(),
        };
        let label = if start == end {
            t::boxes_page_single(start as u64 + 1, desc)
        } else {
            t::boxes_pages_range(format!("{}–{}", start + 1, end + 1), desc)
        };
        let start_page = start;
        sizes = sizes.child(
            ListRow::new(label.clone())
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut App| set_boxes_page(s, start_page))
                .build(k)
                .key(format!("boxes-size-{start}")),
        );
    }
    body = body.child(sizes);
    body.child(props_colour_section(st, k)).child(props_annots_section(st, k)).child(props_hidden_section(st, k))
}

fn properties_actions(s: &App, k: &Kit) -> El {
    let st = &s.edit.dc;
    let close_btn = || Button::new(t::close()).variant(ButtonVariant::Submit).on_press(close).build(k).key("properties-close");
    match st.props_tab {
        PropsTab::Info => {
            if fields_dirty(st) {
                let label = if st.strip_metadata { t::props_remove_metadata_btn() } else { t::apply() };
                actions(k)
                    .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
                    .child(Button::new(label).variant(ButtonVariant::Submit).on_press(apply_properties).build(k).key("properties-ok"))
            } else {
                actions(k).child(close_btn())
            }
        }
        PropsTab::Attachments => {
            let mut left = row().gap(6.0).center_y().grow(1.0).shrink().min_w(0.0);
            if let Some(name) = &st.attach_removed {
                left = left
                    .child(
                        text(t::attach_removed_hint(name))
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .truncate_middle()
                            .min_w(0.0),
                    )
                    .child(
                        Button::new(t::undo())
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(undo_attachment)
                            .build(k)
                            .key("attach-undo"),
                    );
            }
            if !st.attachments.is_empty() {
                left = left.child(
                    Button::new(t::attach_add())
                        .variant(ButtonVariant::Outline)
                        .on_press(add_attachment)
                        .build(k)
                        .key("attach-add-footer"),
                );
            }
            actions(k).child(left).child(close_btn())
        }
        _ => actions(k).child(close_btn()),
    }
}

fn properties_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let labels = [
        t::props_tab_info(),
        t::props_tab_security(),
        t::props_tab_fonts(),
        t::props_tab_attachments(),
        t::props_tab_pages(),
    ];
    let tabs = SegmentedControl::new(&labels, Some(st.props_tab.index()))
        .width(None)
        .label(t::properties_title())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            let tab = PropsTab::from_index(i);
            s.edit.dc.props_tab = tab;
            s.edit.dc.props_scroll = None;
            s.edit.dc.props_scroll_frames = 0;
        })
        .build(k)
        .key("props-tabs");
    let content_h = props_body_h(s);
    let inner = match st.props_tab {
        PropsTab::Info => info_tab(s, k),
        PropsTab::Security => security_tab(s, k),
        PropsTab::Fonts => fonts_tab(s, k),
        PropsTab::Attachments => attachments_tab(s, k),
        PropsTab::Pages => boxes_tab(s, k),
    };
    let body = col()
        .w_full()
        .px(16.0)
        .gap(10.0)
        .child(row().w_full().child(tabs))
        .child(
            col()
                .key(format!("props-body-{}", st.props_tab.index()))
                .w_full()
                .h(content_h)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .scroll_edge_fade(16.0)
                .child(inner),
        );
    d.child(body).child(properties_actions(s, k))
}

fn dismiss_attach_error(s: &mut App) {
    s.edit.dc.attach_error = None;
}

/// The document's last neutral hint (metadata removed, attachment saved), leaving with its time
/// left along its foot.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let hint = s.edit.dc.hint.as_ref()?;
    let (msg, at) = (&hint.text, hint.at);
    if Instant::now() >= at + HINT_SHOWN {
        return None;
    }
    let c = &k.c;
    let timer = crate::chrome::Countdown::new(HINT_SHOWN, at);
    let widest = rune::text::measure(msg, &[], k.ty.small_medium, None).0.ceil() + 24.0;
    let avail = if s.canvas[0] > 0.0 { (s.canvas[0] - 32.0).max(0.0) } else { f32::INFINITY };
    let w = widest.min(avail.max(48.0));
    let p = row()
        .key("document-hint-pill")
        .role("status")
        .min_h(28.0)
        .w(w)
        .px(12.0)
        .radius(14.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(text(msg.as_str()).font(k.ty.small_medium).color(c.text_base).wrap_anywhere().shrink().min_w(0.0).py(4.0))
        .child(timer.line("document-hint-time", w, 14.0, k));
    Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
}

/// An attachment save (or add) that failed, in an error pill that stays until it's closed.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.dc.attach_error.clone()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed { key: "document-attach-error", title, about: None, fix: None, details: None, close: dismiss_attach_error },
        k,
    ))
}

// ---- Asking for a password ----

fn try_password(s: &mut App) {
    let Some(tab) = s.tab_mut() else { return };
    let (id, path) = (tab.id, tab.path.clone());
    // The typing stays, selected again if it was wrong (`focus_password`).
    let pw = s.edit.dc.ask.text.clone();
    s.edit.dc.asked = None;
    set_password(&path, Some(pw));
    s.edit.dc.tried.insert(id);
    if let Some(tab) = s.tab_mut() {
        tab.error = None;
    }
    s.start_open(id, path);
}

/// Put the typing in the password field as the prompt comes up, so the password can be typed
/// without clicking the field first; after a wrong password, with what was typed selected, to
/// type again over it. With no prompt up, what was typed goes.
pub fn focus_password(s: &mut App, tx: &mut Tx) {
    let select = |s: &mut App, tx: &mut Tx| {
        let n = s.edit.dc.ask.text.len();
        s.edit.dc.ask.set_selection(0, n);
        tx.focus_when_shown("open-pw", false);
    };
    if let Some(ask) = &mut s.agents.password {
        if !ask.focused {
            ask.focused = true;
            select(s, tx);
        }
        return;
    }
    let Some(tab) = s.tab() else { return };
    let (id, opened) = (tab.id, tab.doc.is_some());
    if !tab.error.as_deref().is_some_and(needs_password) {
        if (!s.edit.dc.ask.text.is_empty() || s.edit.dc.reveal) && opened {
            (s.edit.dc.ask, s.edit.dc.reveal) = (TextEdit::new(""), false);
        }
        return;
    }
    if s.edit.dc.asked != Some(id) {
        s.edit.dc.asked = Some(id);
        if !s.edit.dc.tried.contains(&id) {
            (s.edit.dc.ask, s.edit.dc.reveal) = (TextEdit::new(""), false);
        }
        select(s, tx);
    }
}

/// The password dialog: an agent's request for a file's password (naming the agent; it waits
/// for the answer), else the active tab's, when it needs one to open.
fn password_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if let Some(ask) = &s.agents.password {
        let name = ask.path.file_name().map_or_else(|| ask.path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let asking = Asking { name, agent: Some(ask.session.name()), wrong: ask.wrong, submit: crate::agents::live::give_password, cancel: crate::agents::live::decline_password };
        return prompt(s, k, layer, asking);
    }
    let Some(tab) = s.tab() else { return };
    if !tab.error.as_deref().is_some_and(needs_password) {
        return;
    }
    let asking = Asking { name: tab.title.clone(), agent: None, wrong: s.edit.dc.tried.contains(&tab.id), submit: try_password, cancel: |s: &mut App| s.close_tab(s.active) };
    prompt(s, k, layer, asking);
}

/// Who the password dialog asks for: the file, the agent waiting on it (none when the person opened
/// it), whether the last password was wrong, and what Unlock and Cancel do.
struct Asking {
    name: String,
    agent: Option<String>,
    wrong: bool,
    submit: fn(&mut App),
    cancel: fn(&mut App),
}

/// The password dialog, one for both cases, and calm: a locked file is ordinary. A lock (or the
/// agents' mark when one asks), the file's name as its title, one line under it (an agent's name
/// and that it waits; the password stays here), the field with its eye, then Cancel and Unlock.
/// A wrong password is said quietly under the field, which keeps the typing, selected. Its own
/// card, as About's: whole on its first frame (DESIGN.md), Esc or a click outside cancels.
fn prompt(s: &App, k: &Kit, layer: &mut Vec<El>, a: Asking) {
    let c = &k.c;
    let (submit, cancel) = (a.submit, a.cancel);
    let title = t::password_locked(&a.name);
    let about = match &a.agent {
        Some(agent) => t::password_agent_waiting(agent, crate::brand::NAME),
        None => t::password_protected_about().to_string(),
    };
    // The agents' mark (Settings' Agents icon) when one asks.
    let glyph = if a.agent.is_some() { &ic::MCP } else { &ic::LOCK };
    let reveal = s.edit.dc.reveal;
    let eye = IconButton::new(if reveal { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE })
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(if reveal { t::password_hide() } else { t::password_show() })
        .on_press(|s: &mut App| s.edit.dc.reveal = !s.edit.dc.reveal)
        .build(k)
        .key("open-pw-eye")
        .preserve_focus_on_press(true);
    let field = TextInput::new(&s.edit.dc.ask)
        .secure()
        .revealed(reveal)
        .large()
        .placeholder(t::password())
        .label(t::password())
        .width(None)
        .trailing(eye)
        .on_edit(|s: &mut App| &mut s.edit.dc.ask)
        .on_submit(move |s: &mut App, _tx: &mut Tx| submit(s))
        .build(k)
        .key("open-pw");
    let buttons = row()
        .w_full()
        .gap(8.0)
        .child(Button::new(t::cancel()).variant(ButtonVariant::Neutral).on_press(cancel).build(k).key("open-pw-cancel").grow(1.0))
        .child(Button::new(t::password_unlock()).variant(ButtonVariant::Submit).on_press(submit).build(k).key("open-pw-ok").grow(1.0));
    let heading = col()
        .key("open-pw-head")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .items_center()
        .gap(6.0)
        .child(text(title.clone()).font(TextStyle { size: 17.0, weight: 650.0, ..k.ty.ui_medium }.lh(22.0)).color(c.text_strong).wrap_anywhere().align(rune::Align::Center).w_full().min_w(0.0))
        .child(text(about.clone()).font(k.ty.ui.lh(20.0)).color(c.text_muted).wrap_anywhere().align(rune::Align::Center).w_full().min_w(0.0));
    let card = col()
        .key("open-password-dialog")
        .role("dialog")
        .label(title)
        .description(about)
        .w_full()
        .max_w(340.0)
        .shrink()
        .min_h(0.0)
        .px(24.0)
        .pt(28.0)
        .pb(20.0)
        .items_center()
        .radius(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(el().size(44.0, 44.0).radius(12.0).fill(c.layer_02).center().child(rune::icon(glyph, 22.0).color(c.icon_base)))
        .child(heading.mt(14.0))
        .child(field.mt(20.0))
        // Its line is kept free, so saying a password didn't work moves nothing.
        .child(row().w_full().min_h(k.ty.ui.line_px()).mt(6.0).justify_center().children(a.wrong.then(|| text(t::password_didnt_work()).font(k.ty.ui).color(c.danger.fg).wrap_anywhere().align(rune::Align::Center).w_full().min_w(0.0).role("alert").key("open-pw-wrong"))))
        .child(buttons.mt(14.0))
        .modal(true, cancel);
    layer.push(el().key("open-password-scrim").absolute(0.0, 0.0).w_full().h_full().fill(c.scrim).a11y_hidden());
    layer.push(col().key("open-password-layer").absolute(0.0, 0.0).w_full().h_full().padding(16.0).center().child(k.elevate(card, &k.elevation.overlay)));
}

// ---- The dialogs ----

fn actions(_k: &Kit) -> El {
    row().w_full().padding(16.0).gap(8.0).justify_end()
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    password_dialog(s, k, layer);
    let Some(which) = s.edit.dc.open else { return };
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let base = |title: String| crate::chrome::dialog("document", title, None, k).width(440.0).fit().open(true).on_close(close);
    let d = |title: String, desc: &str| crate::chrome::dialog("document", title, Some(desc.to_string()), k).width(440.0).fit().open(true).on_close(close);
    let d = match which {
        // Wider for the four choices and Target size's sizes beside its field.
        Which::Reduce => compress_dialog(s, k, d(t::reduce_title().into(), &t::reduce_about(&name)).width(520.0)),
        Which::Encrypt => {
            let title = if encrypted(s) { t::password().to_string() } else { t::encrypt_title(&name) };
            encrypt_dialog(s, k, base(title).width(520.0))
        }
        Which::Properties => {
            let desc = crate::chrome::ellipsize_middle(&name, 64);
            properties_dialog(s, k, d(t::properties_title().into(), &desc).width(560.0))
        }
    };
    d.build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tab::Tab;
    use reader_ops::inspect::{
        AnnotTypeCount, Attachment, ColorInventory, ColorSpaceEntry, FontInfo, Inspector, PageFacts,
        Permissions, Security, Summary,
    };
    use std::sync::Arc;

    const WINDOW: (f32, f32) = (1180.0, 860.0);
    const FRAME: f64 = 1.0 / 60.0;
    const LONG_FILE: &str =
        "very-long-quarterly-engineering-specification-2026-revision-final-archive-copy.pdf";

    fn ranges_to_pages(ranges: &[(usize, usize)]) -> Vec<usize> {
        ranges.iter().flat_map(|&(a, b)| a..=b).collect()
    }

    fn font_seed_pdf() -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F0 4 0 R /F1 5 0 R /F2 6 0 R /F3 7 0 R >> >> /Contents 8 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Symbol >>".to_string(),
            "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, o).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// FontInfo has a private field, so obtain valid values from a tiny parsed PDF and then
    /// fill every public field with the worst-case fixture data.
    fn synthetic_fonts() -> Vec<FontInfo> {
        let insp = Inspector::open(Arc::new(reader_ops::Bytes::Owned(font_seed_pdf())), None)
            .expect("open font seed pdf");
        let mut fonts = insp.fonts(&[0]);
        assert_eq!(fonts.len(), 4, "font seed PDF must provide four font entries");
        fonts.sort_by(|a, b| a.id.cmp(&b.id));

        let long_type0_pages = ranges_to_pages(&[
            (7, 8),
            (18, 18),
            (23, 40),
            (42, 50),
            (52, 63),
            (65, 71),
            (73, 74),
            (76, 115),
            (117, 117),
            (119, 125),
            (127, 128),
            (130, 142),
            (144, 144),
            (146, 155),
            (157, 160),
            (162, 170),
            (172, 180),
            (182, 190),
            (192, 200),
            (202, 210),
            (212, 212),
            (215, 218),
        ]);
        fonts[0].name = "AbcdefSomeVeryLongType0FontName-Regular".into();
        fonts[0].kind = "Type0".into();
        fonts[0].cid_type = Some("CIDFontType2".into());
        fonts[0].format = Some("OpenType".into());
        fonts[0].embedded = true;
        fonts[0].subset = true;
        fonts[0].standard = false;
        fonts[0].encoding = None;
        fonts[0].to_unicode = true;
        fonts[0].pages = long_type0_pages;

        let mut font1_pages = vec![353, 355];
        font1_pages.extend(357..=360);
        font1_pages.extend(362..=365);
        font1_pages.extend(367..=379);
        font1_pages.extend(381..=383);
        fonts[1].name = "BcvrblElectraLTStd-Bold".into();
        fonts[1].kind = "Type1".into();
        fonts[1].cid_type = None;
        fonts[1].format = Some("Type1".into());
        fonts[1].embedded = true;
        fonts[1].subset = true;
        fonts[1].standard = false;
        fonts[1].encoding = Some("WinAnsiEncoding with differences".into());
        fonts[1].to_unicode = true;
        fonts[1].pages = font1_pages;

        let font2_pages = ranges_to_pages(&[
            (20, 22),
            (30, 31),
            (45, 48),
            (55, 58),
            (70, 72),
            (90, 94),
            (101, 104),
            (118, 120),
            (133, 136),
            (150, 154),
            (201, 205),
            (220, 222),
            (240, 244),
            (260, 262),
            (280, 284),
            (300, 302),
            (320, 325),
        ]);
        fonts[2].name = "CvrmnSomeVeryLongUnembeddedTrueTypeFontFamilyName-Book".into();
        fonts[2].kind = "TrueType".into();
        fonts[2].cid_type = None;
        fonts[2].format = None;
        fonts[2].embedded = false;
        fonts[2].subset = false;
        fonts[2].standard = false;
        fonts[2].encoding = Some("Identity-H with custom CMap differences".into());
        fonts[2].to_unicode = false;
        fonts[2].pages = font2_pages;

        fonts[3].name = "BckqpdSymbolStd".into();
        fonts[3].kind = "Type1".into();
        fonts[3].cid_type = None;
        fonts[3].format = Some("Type1".into());
        fonts[3].embedded = true;
        fonts[3].subset = true;
        fonts[3].standard = false;
        fonts[3].encoding = Some("WinAnsiEncoding with differences".into());
        fonts[3].to_unicode = true;
        fonts[3].pages = vec![757, 758];

        fonts
    }

    fn fact_for(rotation: i32, annotations: usize, w: f32, h: f32) -> PageFacts {
        PageFacts {
            rotation,
            annotations,
            media_box: [0.0, 0.0, w, h],
            crop_box: [0.0, 0.0, w, h],
            trim_box: Some([12.0, 12.0, w - 12.0, h - 12.0]),
            bleed_box: Some([6.0, 6.0, w - 6.0, h - 6.0]),
            art_box: None,
            tabs: None,
            duration: None,
            transition: None,
        }
    }

    fn synthetic_page_facts() -> Vec<(reader_core::Size, PageFacts)> {
        let mut out = Vec::with_capacity(869);
        let sizes = [
            reader_core::Size::new(595.28, 841.89),
            reader_core::Size::new(612.0, 792.0),
            reader_core::Size::new(420.0, 595.0),
            reader_core::Size::new(841.89, 1190.55),
            reader_core::Size::new(300.0, 400.0),
        ];
        for i in 0..869 {
            let size = match i {
                0 => sizes[0],
                1 => sizes[1],
                2..=866 => sizes[2],
                867 => sizes[3],
                _ => sizes[4],
            };
            let annotations = if i == 0 { 5 } else if i == 18 { 1 } else { 0 };
            let rotation = if i == 0 { 0 } else if i == 1 { 90 } else { 0 };
            out.push((size, fact_for(rotation, annotations, size.w, size.h)));
        }
        out
    }

    fn synthetic_color_inventory() -> ColorInventory {
        let mut per_page_summary = vec![Vec::new(); 869];
        per_page_summary[0] = vec![
            "RGB".to_string(),
            "Spot (PANTONE 186 C Custom Corporate Spot Profile)".to_string(),
        ];
        ColorInventory {
            entries: vec![
                ColorSpaceEntry {
                    family: "Greyscale".into(),
                    detail: None,
                    pages: ranges_to_pages(&[
                        (63, 64),
                        (646, 646),
                        (681, 681),
                        (684, 684),
                        (690, 691),
                        (713, 713),
                        (717, 719),
                        (722, 723),
                        (785, 802),
                    ]),
                    image_count: 105,
                    used_for_text_or_vector: false,
                },
                ColorSpaceEntry {
                    family: "Indexed".into(),
                    detail: None,
                    pages: vec![12, 34, 540, 577, 614, 621, 659, 666, 667, 670, 702, 703, 708, 709],
                    image_count: 455,
                    used_for_text_or_vector: false,
                },
                ColorSpaceEntry {
                    family: "RGB".into(),
                    detail: None,
                    pages: (1..=869).collect(),
                    image_count: 4323,
                    used_for_text_or_vector: true,
                },
                ColorSpaceEntry {
                    family: "Spot".into(),
                    detail: Some("PANTONE 186 C Custom Corporate Spot Profile".into()),
                    pages: vec![83, 150, 353, 400, 402, 404, 406, 408, 410],
                    image_count: 3,
                    used_for_text_or_vector: true,
                },
            ],
            output_intent: Some("Fogra39L_ISO_Coated_v2_300_ECI_LongUnbreakableOutputIntent".into()),
            has_non_gray: true,
            per_page_summary,
            total_images: 4323,
            non_gray_images: 4323,
        }
    }

    fn synthetic_security() -> Security {
        Security {
            filter: "Standard".into(),
            method: "AES-256".into(),
            version: 5,
            revision: 6,
            key_bits: 256,
            permissions: Permissions {
                print: true,
                print_high_quality: true,
                modify: false,
                copy: false,
                annotate: true,
                fill_forms: true,
                accessibility: true,
                assemble: false,
            },
            encrypt_metadata: true,
            user_password: true,
        }
    }

    fn populate_properties(app: &mut App) {
        let st = &mut app.edit.dc;
        st.open = Some(Which::Properties);
        st.props_tab = PropsTab::Info;
        st.error = None;
        st.hint = None;
        st.strip_metadata = false;
        st.fields = [
            String::from("very-long-quarterly-engineering-specification-2026-revision-final-archive-copy-and-appendices"),
            String::from("Dr. Alexandra Montgomery-Wellington, Principal Systems Architecture Group, Enterprise Platform Division, Global Engineering Organization"),
            String::from("Comprehensive quarterly engineering specification covering architecture, performance, reliability, security, and compliance requirements for the 2026 platform revision"),
            String::from("engineering, specification, quarterly, 2026, revision, final, archive, architecture, performance, reliability, security, compliance, appendix, tables, figures, references"),
        ]
        .map(TextEdit::new);
        st.before = st.fields.each_ref().map(|f| f.text.clone());

        let security = synthetic_security();
        st.meta = Some(Metadata {
            title: Some("very-long-quarterly-engineering-specification-2026-revision-final-archive-copy".into()),
            author: Some("Dr. Alexandra Montgomery-Wellington".into()),
            subject: Some("Quarterly engineering specification".into()),
            keywords: Some("engineering, specification, 2026".into()),
            creator: Some("Enterprise Document Authoring Suite 2026.1 Professional Edition Build 1234567890".into()),
            producer: Some("SomeVeryLongUnbreakableProducerTokenWithoutAnySpacesOrHyphensAtAll0123456789ABCD".into()),
            creation_date: Some("2026-01-15T09:30:00Z".into()),
            modification_date: Some("2026-11-20T18:45:00Z".into()),
            trapped: None,
            custom: Default::default(),
            xmp: None,
            has_xmp: false,
        });
        st.summary = Some(Summary {
            file_size: 248_392_960,
            objects: 1_234_567,
            linearized: true,
            incremental_updates: 3,
            tagged: true,
            page_labels: true,
            javascript: false,
            xmp_bytes: Some(16_384),
            pdfa: Some("2B".into()),
            lang: Some("en-US".into()),
            page_layout: Some("TwoPageRight".into()),
            page_mode: Some("UseOutlines".into()),
            direction: Some("L2R".into()),
            non_full_screen_page_mode: Some("UseOutlines".into()),
            open_action: None,
            fonts: 4,
            images: 4323,
            annotations: 16_628,
            annotation_types: Default::default(),
            media: 0,
            models_3d: 0,
            links: 16_580,
            form_fields: 48,
            xfa: false,
            signatures: 0,
            attachments: 2,
            layers: 0,
            security: Some(security.clone()),
        });
        st.security = Some(security);
        st.sec_open_password = true;
        st.word_stats = Some((123_456, 654_321));
        st.fonts = synthetic_fonts();
        st.attachments = vec![
            Attachment {
                index: 1,
                key: Some("ember-1".into()),
                filename: "very-long-quarterly-financial-report-2026-final-revised-version-3-with-appendix-tables.xlsx".into(),
                description: Some("Quarterly financial report with appendix tables".into()),
                mime: Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into()),
                size: Some(12_345_678),
                created: Some("2026-01-15T09:30:00Z".into()),
                modified: Some("2026-11-20T18:45:00Z".into()),
                relationship: Some("Data".into()),
                page: None,
            },
            Attachment {
                index: 2,
                key: Some("ember-2".into()),
                filename: "very-long-engineering-specification-2026-revision-final-archive-copy-with-attachments.pdf".into(),
                description: Some("Archived engineering specification".into()),
                mime: Some("application/pdf".into()),
                size: Some(98_765_432),
                created: Some("2025-12-01T08:00:00Z".into()),
                modified: Some("2026-02-28T23:59:59Z".into()),
                relationship: Some("Alternative".into()),
                page: None,
            },
        ];
        st.attach_removed = Some("very-long-quarterly-financial-report-2026-final-v3-revised.pdf".into());
        st.attach_error = None;
        st.page_facts = synthetic_page_facts();
        st.color_inventory = Some(synthetic_color_inventory());
        st.annotation_counts = vec![
            AnnotTypeCount { subtype: "Link".into(), count: 16_580, pages: (1..=869).collect() },
            AnnotTypeCount { subtype: "Widget".into(), count: 48, pages: vec![12, 52, 142, 248, 304, 384] },
            AnnotTypeCount {
                subtype: "CustomLongAnnotationSubtype".into(),
                count: 123_456,
                pages: (1..=60).step_by(2).collect(),
            },
        ];
        st.hidden_state = Load::Ready;
        st.hidden_rows = vec![
            HiddenRow { page: 0, reason: reader_core::HiddenBy::Fill, text: "Confidential line painted over by an opaque rectangle".into() },
            HiddenRow { page: 11, reason: reader_core::HiddenBy::Clip, text: "VeryLongUnbreakableClippedTokenOutsideThePageBox0123456789".into() },
            HiddenRow { page: 42, reason: reader_core::HiddenBy::Layer, text: "Text inside a switched-off layer".into() },
            HiddenRow { page: 99, reason: reader_core::HiddenBy::RenderMode, text: "Invisible OCR layer text".into() },
        ];
        st.hidden_total = 250;
        st.boxes_page = 0;
        st.boxes_edit = TextEdit::new("1");
        st.boxes_unit = 0;
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        rt.invalidate();
        for _ in 0..3 {
            rt.frame(FRAME);
        }
    }

    fn clip_rect(r: [f32; 4], clip: [f32; 4]) -> [f32; 4] {
        let x0 = r[0].max(clip[0]);
        let y0 = r[1].max(clip[1]);
        let x1 = (r[0] + r[2]).min(clip[0] + clip[2]);
        let y1 = (r[1] + r[3]).min(clip[1] + clip[3]);
        [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
    }

    fn preview(text: &str) -> String {
        let mut chars = text.chars();
        let head: String = chars.by_ref().take(72).collect();
        if chars.next().is_some() {
            format!("{head}…")
        } else {
            head
        }
    }

    fn check_dialog(rt: &rune::Runtime<App>, tab_name: &str, scroll: &str, out: &mut Vec<String>) {
        let elems = rt.elements();
        let dlg = elems
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("document-dialog") && e.role == "dialog")
            .or_else(|| elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some("document-dialog")));
        let Some(dlg) = dlg else {
            out.push(format!("{tab_name}/{scroll}: dialog key 'document-dialog' not found"));
            return;
        };
        let dlg_rect = dlg.rect;
        let child_prefix = format!("{}/", dlg.path);
        let mut texts: Vec<(&rune::ElementInfo, String, [f32; 4])> = Vec::new();
        for e in &elems {
            if e.exiting || !(e.path == dlg.path || e.path.starts_with(&child_prefix)) {
                continue;
            }
            let Some(text) = e.text.as_deref() else { continue };
            if text.trim().is_empty() || e.role != "text" {
                continue;
            }
            if e.opacity <= 0.01 || e.layer_opacity <= 0.01 {
                continue;
            }

            let label = format!(
                "{tab_name}/{scroll} key={:?} path={} text={:?}",
                e.key,
                e.path,
                preview(text)
            );
            let (rx, ry, rw, rh) = (e.rect[0], e.rect[1], e.rect[2], e.rect[3]);

            // Intersect the dialog rect with every clipping ancestor (the scroll viewport and any
            // rounded clip), so content scrolled outside the viewport is skipped while a real
            // zero-sized text box inside the viewport is still reported.
            let mut clip = dlg_rect;
            let mut prefix = String::new();
            for seg in e.path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                if prefix == e.path {
                    break;
                }
                if let Some(anc) = elems.iter().find(|a| !a.exiting && a.clips && a.path == prefix) {
                    clip = clip_rect(clip, anc.rect);
                }
            }
            let collapsed = rw <= 0.5 || rh <= 0.5;
            let anchor_inside = rx >= clip[0] - 0.5
                && rx <= clip[0] + clip[2] + 0.5
                && ry >= clip[1] - 0.5
                && ry <= clip[1] + clip[3] + 0.5;
            let in_clip = clip_rect(e.rect, clip);
            if in_clip[2] <= 0.5 || in_clip[3] <= 0.5 {
                if collapsed && anchor_inside {
                    out.push(format!("COLLAPSED {label} rect={:?} clip={:?}", e.rect, clip));
                }
                continue;
            }

            if collapsed {
                out.push(format!("COLLAPSED {label} rect={:?} clip={:?}", e.rect, clip));
                continue;
            }
            let visible_dialog = clip_rect(e.visible, dlg_rect);
            if visible_dialog[2] <= 0.5 || visible_dialog[3] <= 0.5 {
                continue;
            }
            if rx < dlg_rect[0] - 0.5 || rx + rw > dlg_rect[0] + dlg_rect[2] + 0.5 {
                out.push(format!(
                    "HORIZONTAL BOUNDS {label} rect={:?} dialog={:?}",
                    e.rect, dlg_rect
                ));
            }

            let inner_w = (rw - e.inset[0] - e.inset[2]).max(0.0);
            let inner_h = (rh - e.inset[1] - e.inset[3]).max(0.0);
            let mut paint = e.rect;
            let mut overflow_x = 0.0f32;
            let mut overflow_y = 0.0f32;
            if let Some([tw, th]) = e.text_size {
                if !e.truncate && tw > inner_w + 1.0 {
                    overflow_x = tw - inner_w;
                    out.push(format!(
                        "TEXT OVERFLOW X {label} text_size=[{tw:.2}, {th:.2}] inner_w={inner_w:.2} overflow={overflow_x:.2} rect={:?} inset={:?} wrap={} truncate={} text_cut={}",
                        e.rect, e.inset, e.wrap, e.truncate, e.text_cut
                    ));
                }
                // Truncation clips horizontally only, so vertical overflow is always a violation.
                if th > inner_h + 1.0 {
                    overflow_y = th - inner_h;
                    out.push(format!(
                        "TEXT OVERFLOW Y {label} text_size=[{tw:.2}, {th:.2}] inner_h={inner_h:.2} overflow={overflow_y:.2} rect={:?} inset={:?} wrap={} truncate={} text_cut={}",
                        e.rect, e.inset, e.wrap, e.truncate, e.text_cut
                    ));
                }
                if overflow_x > 0.0 {
                    paint[0] = rx - overflow_x;
                    paint[2] = rw + 2.0 * overflow_x;
                }
                if overflow_y > 0.0 {
                    let text_bottom = ry + e.inset[1] + th;
                    paint[3] = (text_bottom - ry).max(paint[3]);
                }
            }

            // Keep the painted rect inside the dialog horizontally and inside the ancestor's
            // vertical clip (the scroll viewport), so scroll-clipped rows never collide with the
            // dialog's tabs or footer.
            let clipped = clip_rect(paint, [dlg_rect[0], e.visible[1], dlg_rect[2], e.visible[3]]);
            if clipped[2] <= 0.5 || clipped[3] <= 0.5 {
                continue;
            }
            texts.push((e, label, clipped));
        }

        for i in 0..texts.len() {
            for j in i + 1..texts.len() {
                let (a, la, ra) = &texts[i];
                let (b, lb, rb) = &texts[j];
                if a.path.starts_with(&format!("{}/", b.path)) || b.path.starts_with(&format!("{}/", a.path)) {
                    continue;
                }
                let ox = (ra[0] + ra[2]).min(rb[0] + rb[2]) - ra[0].max(rb[0]);
                let oy = (ra[1] + ra[3]).min(rb[1] + rb[3]) - ra[1].max(rb[1]);
                if ox > 0.5 && oy > 0.5 {
                    out.push(format!(
                        "TEXT OVERLAP {tab_name}/{scroll}: {la} painted={ra:?}  <->  {lb} painted={rb:?} overlap={ox:.2}x{oy:.2}"
                    ));
                }
            }
        }
    }

    fn run_properties_pass(window: (f32, f32), text_scale: f32, pass: &str) -> Vec<String> {
        let app = crate::build_headless_app(window);
        let mut rt = app.headless_runtime(window, rune::Env::new(true, 1.0));
        rt.frame(FRAME);
        if (text_scale - 1.0).abs() > 1e-4 {
            rt.set_system_text_scale(text_scale);
            settle(&mut rt);
            let logical_w = rt.viewport().0;
            assert!(
                logical_w < 408.0,
                "{pass}: logical viewport width {logical_w} must be below 408 pt to exercise narrow layout"
            );
        }
        rt.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            let mut tab = Tab::new(1, PathBuf::from(LONG_FILE));
            tab.title = LONG_FILE.to_string();
            s.tabs.push(tab);
            populate_properties(s);
        });
        settle(&mut rt);

        let saved_attachments = rt.state.edit.dc.attachments.clone();
        let saved_removed = rt.state.edit.dc.attach_removed.clone();
        let tabs = [
            (PropsTab::Info, "Info"),
            (PropsTab::Security, "Security"),
            (PropsTab::Fonts, "Fonts"),
            (PropsTab::Attachments, "Attachments"),
            (PropsTab::Pages, "Pages"),
        ];
        let mut violations = Vec::new();
        for (tab, name) in tabs {
            let label = format!("{pass}/{name}");
            rt.update(|s, _| {
                s.edit.dc.open = Some(Which::Properties);
                s.edit.dc.props_tab = tab;
            });
            settle(&mut rt);
            check_dialog(&rt, &label, "top", &mut violations);
            match tab {
                PropsTab::Info => {
                    rt.update(|s, _| {
                        s.edit.dc.strip_metadata = true;
                        s.edit.dc.fields = std::array::from_fn(|_| TextEdit::new(""));
                    });
                    settle(&mut rt);
                    check_dialog(&rt, &label, "strip", &mut violations);
                    rt.update(|s, _| {
                        s.edit.dc.strip_metadata = false;
                        s.edit.dc.fields = s.edit.dc.before.clone().map(TextEdit::new);
                    });
                    settle(&mut rt);
                }
                PropsTab::Attachments => {
                    let combos = [
                        ("no-removed", None, saved_attachments.clone()),
                        ("removed-empty", saved_removed.clone(), Vec::new()),
                        ("empty", None, Vec::new()),
                    ];
                    for (suffix, removed, attachments) in combos {
                        rt.update(|s, _| {
                            s.edit.dc.attach_removed = removed.clone();
                            s.edit.dc.attachments = attachments;
                        });
                        settle(&mut rt);
                        check_dialog(&rt, &label, suffix, &mut violations);
                    }
                    rt.update(|s, _| {
                        s.edit.dc.attach_removed = saved_removed.clone();
                        s.edit.dc.attachments = saved_attachments.clone();
                    });
                    settle(&mut rt);
                }
                PropsTab::Pages => {
                    rt.update(|_, tx| tx.scroll_key_to("props-colour", 8.0));
                    settle(&mut rt);
                    if let Some(pos) = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("props-colour-table")) {
                        if pos.visible[2] <= 0.5 || pos.visible[3] <= 0.5 {
                            violations.push(format!("{label}/colour: props-colour-table not visible after scroll: rect={:?} visible={:?}", pos.rect, pos.visible));
                        }
                    } else {
                        violations.push(format!("{label}/colour: props-colour-table not found after scroll"));
                    }
                    check_dialog(&rt, &label, "colour", &mut violations);
                    rt.update(|_, tx| tx.scroll_key_to("props-annots", 8.0));
                    settle(&mut rt);
                    if let Some(pos) = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("props-annots-table")) {
                        if pos.visible[2] <= 0.5 || pos.visible[3] <= 0.5 {
                            violations.push(format!("{label}/annotations: props-annots-table not visible after scroll: rect={:?} visible={:?}", pos.rect, pos.visible));
                        }
                    } else {
                        violations.push(format!("{label}/annotations: props-annots-table not found after scroll"));
                    }
                    check_dialog(&rt, &label, "annotations", &mut violations);
                    rt.update(|_, tx| tx.scroll_key_to("props-hidden", 8.0));
                    settle(&mut rt);
                    if let Some(pos) = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("props-hidden-table")) {
                        if pos.visible[2] <= 0.5 || pos.visible[3] <= 0.5 {
                            violations.push(format!("{label}/hidden: props-hidden-table not visible after scroll: rect={:?} visible={:?}", pos.rect, pos.visible));
                        }
                    } else {
                        violations.push(format!("{label}/hidden: props-hidden-table not found after scroll"));
                    }
                    check_dialog(&rt, &label, "hidden", &mut violations);
                }
                _ => {}
            }
        }
        violations
    }

    #[cfg(feature = "fs")]
    #[test]
    fn show_hidden_text_scrolls_section_into_view_on_open() {
        crate::init_headless_process();
        // One-page PDF with RGB drawing and two annotations so the async colour/annotation
        // sections populate above `props-hidden`, and no hidden text so `props-hidden-empty`
        // renders at the foot of the Pages tab.
        let content = "1 0 0 rg 10 10 100 100 re f 0 0 1 RG 20 20 50 50 re S";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R 6 0 R] >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Annot /Subtype /Highlight /Rect [50 700 200 720] /QuadPoints [50 720 200 720 50 700 200 700] >>".to_string(),
            "<< /Type /Annot /Subtype /Square /Rect [50 600 150 660] >>".to_string(),
        ];
        let mut pdf = String::from("%PDF-1.7\n");
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let xref = pdf.len();
        pdf += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        for o in offsets {
            pdf += &format!("{o:010} 00000 n \n");
        }
        pdf += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1);

        let dir = std::env::temp_dir().join(format!("reader-props-hidden-scroll-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.pdf");
        std::fs::write(&path, pdf.as_bytes()).unwrap();

        let window = (1180.0, 620.0);
        let mut rt = crate::build_headless_app(window).headless_runtime(window, rune::Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.update(|s, _| {
            s.bench = true;
            s.tabs.clear();
            s.open_path(path.clone());
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.tab().is_none_or(|t| t.doc.is_none()) {
            assert!(std::time::Instant::now() < deadline, "timed out opening PDF");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        settle(&mut rt);

        rt.update(|s, tx| open_properties_section(s, PropsTab::Pages, PropsSection::HiddenText, tx));
        while rt.state.edit.dc.props_rx.is_some()
            || rt.state.edit.dc.hidden_rx.is_some()
            || rt.state.edit.dc.props_scroll.is_some()
        {
            assert!(std::time::Instant::now() < deadline, "timed out settling Show hidden text");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        settle(&mut rt);

        let els = rt.elements();
        let find = |key: &str| {
            els.iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing element {key}"))
        };
        let body = find("props-body-4");
        let hidden = find("props-hidden");
        let empty = find("props-hidden-empty");
        let close_btn = find("properties-close");
        let body_bottom = body.rect[1] + body.rect[3];
        assert!(
            hidden.rect[1] >= body.rect[1] - 0.5 && hidden.rect[1] + hidden.rect[3] <= body_bottom + 0.5,
            "props-hidden clipped: hidden={:?} visible={:?} body={:?}",
            hidden.rect,
            hidden.visible,
            body.rect
        );
        assert!(
            (empty.visible[3] - empty.rect[3]).abs() <= 0.5 && empty.rect[1] + empty.rect[3] <= body_bottom + 0.5,
            "props-hidden-empty clipped: empty={:?} visible={:?} body={:?}",
            empty.rect,
            empty.visible,
            body.rect
        );
        assert!(
            empty.rect[1] + empty.rect[3] <= close_btn.rect[1] + 0.5,
            "props-hidden-empty overlaps Close: empty={:?} close={:?}",
            empty.rect,
            close_btn.rect
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn properties_dialog_no_text_overlap_across_all_tabs() {
        crate::init_headless_process();
        let mut violations = Vec::new();
        violations.extend(run_properties_pass(WINDOW, 1.0, "standard"));
        violations.extend(run_properties_pass((580.0, 480.0), 1.5, "narrow"));

        assert!(
            violations.is_empty(),
            "properties dialog text geometry violations ({}):
{}",
            violations.len(),
            violations.join("
")
        );
    }

    fn check_bounded_surface(
        rt: &rune::Runtime<App>,
        container_key: &str,
        label: &str,
        out: &mut Vec<String>,
    ) -> Option<[f32; 4]> {
        let elems = rt.elements();
        let dlg = elems
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(container_key))?;
        let dlg_rect = dlg.rect;
        let (vw, vh) = rt.viewport();
        if dlg_rect[0] < -1.0
            || dlg_rect[1] < -1.0
            || dlg_rect[0] + dlg_rect[2] > vw + 1.0
            || dlg_rect[1] + dlg_rect[3] > vh + 1.0
        {
            out.push(format!(
                "VIEWPORT {label}: container {container_key:?} rect={dlg_rect:?} viewport=({vw:.1}, {vh:.1})"
            ));
        }
        let child_prefix = format!("{}/", dlg.path);
        let mut texts: Vec<(&rune::ElementInfo, String, [f32; 4])> = Vec::new();
        for e in &elems {
            if e.exiting || !(e.path == dlg.path || e.path.starts_with(&child_prefix)) {
                continue;
            }
            let Some(text) = e.text.as_deref() else { continue };
            if text.trim().is_empty() || e.role != "text" {
                continue;
            }
            if e.opacity <= 0.01
                || e.layer_opacity <= 0.01
                || e.text_color.is_some_and(|c| c.a <= 0.01)
            {
                continue;
            }
            let [rx, ry, rw, rh] = e.rect;
            let mut clip = dlg_rect;
            let mut prefix = String::new();
            for seg in e.path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                if prefix == e.path {
                    break;
                }
                if let Some(anc) = elems.iter().find(|a| !a.exiting && a.clips && a.path == prefix) {
                    clip = clip_rect(clip, anc.rect);
                }
            }
            let tag = format!("{label} key={:?} text={:?}", e.key, preview(text));
            let collapsed = rw <= 0.5 || rh <= 0.5;
            let anchor_inside = rx >= clip[0] - 0.5
                && rx <= clip[0] + clip[2] + 0.5
                && ry >= clip[1] - 0.5
                && ry <= clip[1] + clip[3] + 0.5;
            let in_clip = clip_rect(e.rect, clip);
            if in_clip[2] <= 0.5 || in_clip[3] <= 0.5 {
                if collapsed && anchor_inside {
                    out.push(format!("COLLAPSED {tag} rect={:?} clip={clip:?}", e.rect));
                }
                continue;
            }
            if collapsed {
                out.push(format!("COLLAPSED {tag} rect={:?} clip={clip:?}", e.rect));
                continue;
            }
            let visible_dialog = clip_rect(e.visible, dlg_rect);
            if visible_dialog[2] <= 0.5 || visible_dialog[3] <= 0.5 {
                continue;
            }
            if rx < dlg_rect[0] - 0.5 || rx + rw > dlg_rect[0] + dlg_rect[2] + 0.5 {
                out.push(format!(
                    "HORIZONTAL BOUNDS {tag} rect={:?} container={dlg_rect:?}",
                    e.rect
                ));
            }
            let inner_w = (rw - e.inset[0] - e.inset[2]).max(0.0);
            let inner_h = (rh - e.inset[1] - e.inset[3]).max(0.0);
            let mut paint = e.rect;
            if let Some([tw, th]) = e.text_size {
                if !e.truncate && tw > inner_w + 1.0 {
                    let over = tw - inner_w;
                    out.push(format!(
                        "TEXT OVERFLOW X {tag} text_size=[{tw:.2}, {th:.2}] inner_w={inner_w:.2} overflow={over:.2} rect={:?}",
                        e.rect
                    ));
                    paint[0] = rx - over;
                    paint[2] = rw + 2.0 * over;
                }
                if !e.clips && !(e.truncate && e.wrap) && th > inner_h + 1.0 {
                    out.push(format!(
                        "TEXT OVERFLOW Y {tag} text_size=[{tw:.2}, {th:.2}] inner_h={inner_h:.2} overflow={:.2} rect={:?}",
                        th - inner_h,
                        e.rect
                    ));
                    paint[3] = (e.inset[1] + th).max(paint[3]);
                }
            }
            let clipped = clip_rect(paint, [dlg_rect[0], e.visible[1], dlg_rect[2], e.visible[3]]);
            if clipped[2] > 0.5 && clipped[3] > 0.5 {
                texts.push((e, tag, clipped));
            }
        }
        for i in 0..texts.len() {
            for j in i + 1..texts.len() {
                let (a, la, ra) = &texts[i];
                let (b, lb, rb) = &texts[j];
                if a.path.starts_with(&format!("{}/", b.path))
                    || b.path.starts_with(&format!("{}/", a.path))
                {
                    continue;
                }
                let ox = (ra[0] + ra[2]).min(rb[0] + rb[2]) - ra[0].max(rb[0]);
                let oy = (ra[1] + ra[3]).min(rb[1] + rb[3]) - ra[1].max(rb[1]);
                if ox > 0.5 && oy > 0.5 {
                    out.push(format!(
                        "TEXT OVERLAP {label}: {la} {ra:?} <-> {lb} {rb:?} overlap={ox:.2}x{oy:.2}"
                    ));
                }
            }
        }
        Some(dlg_rect)
    }

    /// Check painted glyphs inside a centered modal card's horizontal content bounds (`card` inset
    /// by `pad_x` on each side). Allows 1.5 device px on the left for glyph left side-bearing.
    /// Returns `(min_x, max_x)` of glyphs inside the optional `y_band` (in window points).
    fn check_card_glyphs(
        rt: &rune::Runtime<App>,
        card: [f32; 4],
        pad_x: f32,
        y_band: Option<[f32; 2]>,
        label: &str,
        out: &mut Vec<String>,
    ) -> Option<[f32; 2]> {
        let px = rt.input_scale();
        let px = if px.is_finite() && px > 0.0 { px } else { 1.0 };
        let left = (card[0] + pad_x) * px;
        let top = card[1] * px;
        let right = (card[0] + card[2] - pad_x) * px;
        let bottom = (card[1] + card[3]) * px;
        let mut found = 0usize;
        let mut band_bounds: Option<[f32; 2]> = None;
        let card_px = [card[0] * px, card[1] * px, card[2] * px, card[3] * px];
        let instances = rt.instances();
        // Start scanning after the card's own background quad so background page/start-screen
        // glyphs behind the modal scrim are excluded.
        let start_idx = instances
            .iter()
            .rposition(|i| {
                i.kind() != Some(rune::render::Kind::Glyph)
                    && (i.rect[0] - card_px[0]).abs() <= 2.0 * px
                    && (i.rect[1] - card_px[1]).abs() <= 2.0 * px
                    && (i.rect[2] - card_px[2]).abs() <= 2.0 * px
                    && (i.rect[3] - card_px[3]).abs() <= 2.0 * px
            })
            .map_or(0, |idx| idx + 1);
        for inst in &instances[start_idx..] {
            if inst.kind() != Some(rune::render::Kind::Glyph) {
                continue;
            }
            let [x, y, w, h] = inst.rect;
            let cy = y + h * 0.5;
            if cy < top - 0.5 || cy > bottom + 0.5 {
                continue;
            }
            let mut c = inst.clip;
            if let Some(node) = rt.spatial_nodes().get(inst.spatial_id() as usize) {
                c = [c[0].max(node.clip[0]), c[1].max(node.clip[1]), c[2].min(node.clip[2]), c[3].min(node.clip[3])];
            }
            let (vx0, vy0) = (x.max(c[0]), y.max(c[1]));
            let (vx1, vy1) = ((x + w).min(c[2]), (y + h).min(c[3]));
            if vx1 <= vx0 + 0.05 || vy1 <= vy0 + 0.05 {
                continue;
            }
            found += 1;
            if vx0 < left - 1.5 * px || vx1 > right + 0.5 * px {
                out.push(format!(
                    "GLYPH OVERFLOW {label}: glyph [{vx0:.1}, {vx1:.1}] outside content [{left:.1}, {right:.1}] (rect={:?})",
                    inst.rect
                ));
                break;
            }
            if let Some([by0, by1]) = y_band
                && cy >= by0 * px - 0.5
                && cy <= by1 * px + 0.5
            {
                let (lx0, lx1) = (vx0 / px, vx1 / px);
                band_bounds = Some(match band_bounds {
                    Some([a, b]) => [a.min(lx0), b.max(lx1)],
                    None => [lx0, lx1],
                });
            }
        }
        assert!(found > 0, "{label}: expected painted glyphs inside card {card:?}");
        band_bounds
    }

    #[test]
    fn filename_overflow_dialog_geometry() {
        crate::init_headless_process();
        const ISSUE_FILE: &str = "A_VERY_LARGE_FILE_NAME_JUST_INVENTED.pdf";
        const LONG_UNDERSCORE: &str =
            "A_VERY_LARGE_FILE_NAME_JUST_INVENTED_WITH_UNDERSCORES_01234567890_FINAL_COPY.pdf";
        const SPACED_FILE: &str = "A VERY LARGE FILE NAME JUST INVENTED.pdf";
        const SHORT_FILE: &str = "Budget.pdf";
        assert_eq!(LONG_UNDERSCORE.chars().count(), 80);

        let mut violations = Vec::new();

        // 1. Password dialog (#963): exact issue filename, 80-char unbroken underscore filename,
        // narrow viewport (16 pt margin), spaced filename (clean word wrap + centered), and short
        // filename (1 line + centered).
        for (tag, win, file) in [
            ("password-issue-963", WINDOW, ISSUE_FILE),
            ("password-80-char", WINDOW, LONG_UNDERSCORE),
            ("password-narrow", (340.0, 600.0), ISSUE_FILE),
            ("password-spaced", WINDOW, SPACED_FILE),
            ("password-short", WINDOW, SHORT_FILE),
        ] {
            let mut rt = crate::build_headless_app(win).headless_runtime(win, rune::Env::new(false, 1.0));
            rt.frame(FRAME);
            rt.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                let mut tab = Tab::new(1, PathBuf::from(file));
                tab.title = file.to_string();
                tab.error = Some("This file is password-protected.".to_string());
                s.tabs.push(tab);
            });
            settle(&mut rt);
            let card = check_bounded_surface(&rt, "open-password-dialog", tag, &mut violations)
                .unwrap_or_else(|| panic!("{tag}: missing open-password-dialog"));

            if tag == "password-narrow" {
                assert!(
                    card[0] >= 15.5 && card[2] <= win.0 - 32.0 + 0.5,
                    "{tag}: card must respect 16 pt outer layer margin: card={card:?}"
                );
            }

            let title_str = t::password_locked(file);
            let title_el = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.text.as_deref() == Some(title_str.as_str()))
                .unwrap_or_else(|| panic!("{tag}: missing password title text"));
            let title_band = [title_el.rect[1], title_el.rect[1] + title_el.rect[3]];
            let glyph_span = check_card_glyphs(&rt, card, 24.0, Some(title_band), tag, &mut violations)
                .unwrap_or_else(|| panic!("{tag}: expected painted title glyphs"));
            let [tw, th] = title_el.text_size.expect("title text_size");
            let inner_w = title_el.rect[2] - title_el.inset[0] - title_el.inset[2];
            if file == ISSUE_FILE || file == LONG_UNDERSCORE {
                assert!(th > 26.0, "{tag}: long unbroken filename must wrap onto multiple lines: th={th:.1}");
            }
            if file == SHORT_FILE {
                assert!(th <= 26.0, "{tag}: short title should stay on one line, got th={th:.1}");
            }
            if file == SPACED_FILE {
                assert!(
                    th > 26.0 && th <= 72.0,
                    "{tag}: spaced filename should wrap cleanly across 2-3 lines without breaking short words: th={th:.1}"
                );
                assert!(
                    tw <= inner_w + 1.0,
                    "{tag}: spaced filename text_size width {tw:.1} exceeded inner_w {inner_w:.1}"
                );
            }
            if file == SHORT_FILE || file == SPACED_FILE {
                let card_mid = card[0] + card[2] * 0.5;
                let glyph_mid = (glyph_span[0] + glyph_span[1]) * 0.5;
                assert!(
                    (glyph_mid - card_mid).abs() <= 4.0,
                    "{tag}: title glyphs should stay centered in card: glyph_mid={glyph_mid:.1} vs card_mid={card_mid:.1} (span={glyph_span:?}, card={card:?})"
                );
            }
        }

        // 1b. Wrong-password alert must not shift the Unlock button vertically.
        {
            let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(false, 1.0));
            rt.frame(FRAME);
            rt.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                let mut tab = Tab::new(1, PathBuf::from(ISSUE_FILE));
                tab.title = ISSUE_FILE.to_string();
                tab.error = Some("This file is password-protected.".to_string());
                s.tabs.push(tab);
            });
            settle(&mut rt);
            let ok_before = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("open-pw-ok")).unwrap().rect[1];
            rt.update(|s, _| {
                s.edit.dc.tried.insert(1);
            });
            settle(&mut rt);
            let card = check_bounded_surface(&rt, "open-password-dialog", "password-wrong", &mut violations)
                .expect("missing open-password-dialog (wrong)");
            let _ = check_card_glyphs(&rt, card, 24.0, None, "password-wrong", &mut violations);
            let ok_after = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("open-pw-ok")).unwrap().rect[1];
            assert!(
                (ok_after - ok_before).abs() <= 0.5,
                "wrong-password alert must not shift Unlock button: before={ok_before:.1}, after={ok_after:.1}"
            );
        }

        // 1c. Short viewport at 1.5x text scale with 80-char filename keeps card & buttons in viewport.
        {
            let mut rt = crate::build_headless_app((580.0, 480.0))
                .headless_runtime((580.0, 480.0), rune::Env::new(false, 1.0));
            rt.frame(FRAME);
            rt.set_system_text_scale(1.5);
            settle(&mut rt);
            rt.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                let mut tab = Tab::new(1, PathBuf::from(LONG_UNDERSCORE));
                tab.title = LONG_UNDERSCORE.to_string();
                tab.error = Some("This file is password-protected.".to_string());
                s.tabs.push(tab);
            });
            settle(&mut rt);
            let card = check_bounded_surface(&rt, "open-password-dialog", "password-short-vp", &mut violations)
                .expect("missing open-password-dialog (short-vp)");
            let (_, vh) = rt.viewport();
            assert!(
                card[1] >= 15.5 && card[1] + card[3] <= vh - 15.5,
                "password-short-vp: card must fit inside 16 pt vertical viewport margins: card={card:?}, vh={vh:.1}"
            );
            let ok = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("open-pw-ok")).unwrap();
            assert!(
                ok.rect[1] + ok.rect[3] <= card[1] + card[3] + 0.5,
                "password-short-vp: Unlock button must remain inside card: ok={:?} card={card:?}",
                ok.rect
            );
        }

        // 1d. Agent-requested password dialog with 80-char filename and long unbroken agent name.
        {
            let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(false, 1.0));
            rt.frame(FRAME);
            let (reply, _rx) = std::sync::mpsc::sync_channel(1);
            rt.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                s.agents.password = Some(crate::agents::PasswordAsk {
                    id: 1,
                    session: crate::agents::Session {
                        host: crate::agents::Host::Local(
                            "unbroken_agent_client_identifier_0123456789_without_spaces".to_string(),
                        ),
                        id: "1".to_string(),
                    },
                    path: PathBuf::from(LONG_UNDERSCORE),
                    reply,
                    focused: false,
                    wrong: false,
                });
            });
            settle(&mut rt);
            let card = check_bounded_surface(&rt, "open-password-dialog", "password-agent", &mut violations)
                .expect("missing open-password-dialog (agent)");
            let _ = check_card_glyphs(&rt, card, 24.0, None, "password-agent", &mut violations);
        }

        // 2. Sibling filename-interpolating dialogs & cards with 80-char unbroken underscore filename.
        let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(false, 1.0));
        rt.frame(FRAME);
        let reset_tab = |rt: &mut rune::Runtime<App>, error: Option<String>| {
            rt.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                s.edit.closing = None;
                s.edit.signed_save = None;
                s.edit.dc.open = None;
                s.edit.dc.hint = None;
                s.edit.fl.open = false;
                s.edit.pa.open = false;
                s.export.open = None;
                s.recovery.changed = None;
                s.recovery.failed = None;
                s.recovery.result = None;
                s.pending_gotor = None;
                s.gotor_notice = None;
                let mut tab = Tab::new(1, PathBuf::from(LONG_UNDERSCORE));
                tab.title = LONG_UNDERSCORE.to_string();
                tab.error = error;
                s.tabs.push(tab);
            });
        };

        // Failed / damaged document card (chrome::failed)
        reset_tab(&mut rt, Some("corrupt xref stream".to_string()));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "failed", "failed-card", &mut violations)
            .expect("missing failed card");

        // Closing unsaved changes dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.edit.closing = Some(crate::edit::Closing::Tab(1)));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "closing-dialog", "closing", &mut violations)
            .expect("missing closing-dialog");

        // Signed-save dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.edit.signed_save = Some(1));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "signed-save-dialog", "signed-save", &mut violations)
            .expect("missing signed-save-dialog");

        // File-changed dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.recovery.changed = Some(1));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "file-changed-dialog", "file-changed", &mut violations)
            .expect("missing file-changed-dialog");

        // Save-failed & recovery-result closable dialogs: verify bounds and close-button clearance.
        for (tag, key) in [
            ("save-failed", "save-failed-dialog"),
            ("recovery-result", "recovery-result-dialog"),
        ] {
            reset_tab(&mut rt, None);
            rt.update(|s, _| {
                if key == "save-failed-dialog" {
                    s.recovery.failed = Some((1, "permission denied".to_string()));
                } else {
                    s.recovery.result = Some((
                        t::recovery_title().to_string(),
                        t::recovery_own_changes(LONG_UNDERSCORE),
                    ));
                }
            });
            settle(&mut rt);
            let _ = check_bounded_surface(&rt, key, tag, &mut violations)
                .unwrap_or_else(|| panic!("missing {key}"));
            let els = rt.elements();
            let dlg = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap();
            let close_btn = els
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some("close") && e.path.starts_with(&format!("{}/", dlg.path)))
                .unwrap_or_else(|| panic!("{tag}: missing close button"));
            if close_btn.rect[0] + close_btn.rect[2] > dlg.rect[0] + dlg.rect[2] + 0.5 {
                violations.push(format!("{tag}: close button {:?} escapes dialog {:?}", close_btn.rect, dlg.rect));
            }
            let header = els
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some("header") && e.path.starts_with(&format!("{}/", dlg.path)))
                .unwrap_or_else(|| panic!("{tag}: missing header"));
            let head_prefix = format!("{}/", header.path);
            for e in &els {
                if !e.exiting
                    && e.role == "text"
                    && e.path.starts_with(&head_prefix)
                    && e.rect[0] + e.rect[2] > close_btn.rect[0] + 0.5
                {
                    violations.push(format!(
                        "{tag}: header text {:?} overlaps/passes close button {:?}",
                        e.rect, close_btn.rect
                    ));
                }
            }
        }

        // GoToR confirm-outside dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| {
            s.pending_gotor = Some(crate::nav::PendingGoToR::ConfirmOutside {
                source_tab_id: 1,
                resolved: PathBuf::from(format!("/tmp/{LONG_UNDERSCORE}")),
                display_name: LONG_UNDERSCORE.to_string(),
                reason: reader_core::gotor::Outside::ParentEscape,
                dest: None,
                new_window: None,
            });
        });
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "gotor-confirm-dialog", "gotor-confirm", &mut violations)
            .expect("missing gotor-confirm-dialog");

        // GoToR pick-sandboxed dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| {
            s.pending_gotor = Some(crate::nav::PendingGoToR::PickSandboxed {
                file_name: LONG_UNDERSCORE.to_string(),
                relative_hint: format!("docs/{LONG_UNDERSCORE}"),
                dest: None,
                new_window: None,
            });
        });
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "gotor-find-dialog", "gotor-find", &mut violations)
            .expect("missing gotor-find-dialog");

        // Reduce File Size dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.edit.dc.open = Some(Which::Reduce));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "document-dialog", "reduce", &mut violations)
            .expect("missing document-dialog (Reduce)");

        // Encrypt dialog: unencrypted (filename in title) AND encrypted (filename in password_dialog_about)
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.edit.dc.open = Some(Which::Encrypt));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "document-dialog", "encrypt", &mut violations)
            .expect("missing document-dialog (Encrypt)");

        let enc_path = PathBuf::from(LONG_UNDERSCORE);
        remember_password(&enc_path, "test-secret".to_string());
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "document-dialog", "encrypt-already-encrypted", &mut violations)
            .expect("missing document-dialog (Encrypt already encrypted)");
        set_password(&enc_path, None);

        // Properties dialog (80-char underscore filename at 1.0x and narrow 1.5x text scale)
        reset_tab(&mut rt, None);
        rt.update(|s, _| populate_properties(s));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "document-dialog", "properties", &mut violations)
            .expect("missing document-dialog (Properties)");

        let mut rt_narrow = crate::build_headless_app((580.0, 480.0))
            .headless_runtime((580.0, 480.0), rune::Env::new(false, 1.0));
        rt_narrow.frame(FRAME);
        rt_narrow.set_system_text_scale(1.5);
        settle(&mut rt_narrow);
        rt_narrow.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            let mut tab = Tab::new(1, PathBuf::from(LONG_UNDERSCORE));
            tab.title = LONG_UNDERSCORE.to_string();
            s.tabs.push(tab);
            populate_properties(s);
        });
        settle(&mut rt_narrow);
        let _ = check_bounded_surface(&rt_narrow, "document-dialog", "properties-narrow-1.5x", &mut violations)
            .expect("missing document-dialog (Properties 1.5x)");

        // Export dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| s.export.open = Some(crate::export::Kind::Markdown));
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "export-dialog", "export", &mut violations)
            .expect("missing export-dialog");

        // Flatten dialog
        reset_tab(&mut rt, None);
        rt.update(|s, _| {
            s.edit.fl.open = true;
            s.edit.fl.form_count = 2;
            s.edit.fl.markup_count = 1;
        });
        settle(&mut rt);
        let _ = check_bounded_surface(&rt, "flatten-dialog", "flatten", &mut violations)
            .expect("missing flatten-dialog");

        // Certificate dialog on a short window: header and footer must never overlap.
        {
            let mut rt_cert = crate::build_headless_app((600.0, 260.0))
                .headless_runtime((600.0, 260.0), rune::Env::new(false, 1.0));
            rt_cert.frame(FRAME);
            let doc = reader_core::Document::from_bytes(edit::blank_pdf(200.0, 300.0), None).unwrap();
            rt_cert.update(|s, _| {
                s.tabs.clear();
                s.active = 0;
                let mut tab = Tab::new(1, PathBuf::from(LONG_UNDERSCORE));
                tab.title = LONG_UNDERSCORE.to_string();
                tab.doc = Some(doc.clone());
                s.tabs.push(tab);
                crate::edit::sign::certificate::open(s);
            });
            settle(&mut rt_cert);
            let _ = check_bounded_surface(&rt_cert, "certificate-dialog", "certificate-short-win", &mut violations)
                .expect("missing certificate-dialog");
            let els = rt_cert.elements();
            let header = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("header")).expect("cert header");
            let footer = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("footer")).expect("cert footer");
            if footer.rect[1] < header.rect[1] + header.rect[3] - 0.5 {
                violations.push(format!(
                    "certificate-short-win: footer {:?} overlaps header {:?}",
                    footer.rect, header.rect
                ));
            }
        }

        // GoToR error pill and document hint pill (narrow viewport with 80-char underscore filename)
        let mut rt_pill = crate::build_headless_app((480.0, 400.0))
            .headless_runtime((480.0, 400.0), rune::Env::new(false, 1.0));
        rt_pill.frame(FRAME);
        rt_pill.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            let mut tab = Tab::new(1, PathBuf::from(LONG_UNDERSCORE));
            tab.title = LONG_UNDERSCORE.to_string();
            s.tabs.push(tab);
            s.gotor_notice = Some((t::gotor_not_found(LONG_UNDERSCORE), None));
        });
        settle(&mut rt_pill);
        let _ = check_bounded_surface(&rt_pill, "gotor-error", "gotor-error-pill", &mut violations)
            .expect("missing gotor-error pill");

        rt_pill.update(|s, _| {
            s.gotor_notice = None;
            s.edit.dc.hint = Some(Hint {
                text: t::attach_saved_hint(LONG_UNDERSCORE),
                at: Instant::now(),
            });
        });
        settle(&mut rt_pill);
        let _ = check_bounded_surface(&rt_pill, "document-hint-pill", "document-hint-pill", &mut violations)
            .expect("missing document-hint-pill");

        assert!(
            violations.is_empty(),
            "filename overflow dialog geometry violations ({}):\n{}",
            violations.len(),
            violations.join("\n")
        );
    }
}
