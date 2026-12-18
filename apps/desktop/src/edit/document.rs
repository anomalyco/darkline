//! Document-wide edits: Reduce File Size, Encrypt (on an encrypted file: Change Password and
//! Remove Password), Properties, and the password an encrypted file opens with. Each asks in a
//! rune-kit `Dialog`. A reduced copy is saved where the save sheet says; passwords rewrite the
//! file (always a rewrite, per the save policy); properties are an edit, undone with the others
//! and saved with ⌘S.

use reader_i18n::{Msg, msg, t};
use crate::app::App;
use reader_ops::edit::{self, EditDoc, EncryptOptions, Metadata, Op, SaveMode, SaveOptions};
use rune::{El, FileDialogOptions, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Field, IconButton, IconButtonVariant, Kit, SegmentedControl, TextInput};
use rune_theme_opencode::icons as ic;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Reduce,
    /// Encrypt, or with a password already, Password (change it or remove it).
    Encrypt,
    Properties,
}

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

#[derive(Default)]
pub struct State {
    pub open: Option<Which>,
    /// Reduce File Size: 0 lossless, 1 images to 150 dpi, 2 images to 72 dpi, 3 (`TARGET`) the
    /// finest copy under `target` bytes.
    pub level: usize,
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
    meta: Option<Metadata>,
    pub error: Option<String>,
    /// Password asked for a tab: typed, shown as typed (the field's eye), and the tabs whose last
    /// try failed.
    pub ask: TextEdit,
    reveal: bool,
    tried: HashSet<u64>,
    /// The tab whose password prompt has had its field focused.
    asked: Option<u64>,
}

// ---- Passwords ----

/// The passwords files were opened with this session, in memory only.
/// Wiped from memory when replaced or removed (security audit M-4).
static PASSWORDS: Mutex<Option<HashMap<PathBuf, zeroize::Zeroizing<String>>>> = Mutex::new(None);

pub fn password(path: &Path) -> Option<String> {
    PASSWORDS.lock().unwrap().as_ref().and_then(|m| m.get(path).map(|p| p.to_string()))
}

/// A password the person gave an agent's request for `path`: remembered as if typed to open it.
#[cfg(feature = "agents")]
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
        "properties" => open(s, Which::Properties, tx),
        "reduce" => open(s, Which::Reduce, tx),
        "encrypt" => open(s, Which::Encrypt, tx),
        _ => {}
    }
}

pub fn open(s: &mut App, which: Which, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return;
    }
    close(s);
    s.popup = None;
    let st = &mut s.edit.dc;
    st.open = Some(which);
    st.error = None;
    match which {
        Which::Reduce => {
            if st.target == 0 {
                st.target = PRESETS[1];
            }
            (st.other, st.other_bad) = (TextEdit::new(""), false);
            s.edit.dc.signed = s.tab().and_then(|t| t.edit.editor.as_ref()).is_some_and(|e| e.doc.signatures() > 0);
            start_compress(s);
        }
        Which::Encrypt => {
            st.pw = TextEdit::new("");
            st.pw2 = TextEdit::new("");
            tx.focus_when_shown("doc-pw", false);
        }
        Which::Properties => {
            let Some(ed) = super::editor(s) else { return };
            let m = edit::get_metadata(&ed.doc, false);
            let v = [m.title.clone(), m.author.clone(), m.subject.clone(), m.keywords.clone()].map(Option::unwrap_or_default);
            s.edit.dc.fields = v.clone().map(TextEdit::new);
            s.edit.dc.before = v;
            s.edit.dc.meta = Some(m);
            tx.focus_when_shown("doc-title", false);
        }
    }
}

fn close(s: &mut App) {
    let st = &mut s.edit.dc;
    st.open = None;
    st.job += 1;
    if let Some(c) = st.cancel.take() {
        c.cancel();
    }
    st.result = None;
    st.pw = TextEdit::new("");
    st.pw2 = TextEdit::new("");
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
    let (level, target) = (s.edit.dc.level, s.edit.dc.target);
    let Some(tab) = s.tab() else { return };
    let path = tab.path.clone();
    let Some(ed) = super::editor(s) else { return };
    let doc = ed.doc.clone();
    let st = &mut s.edit.dc;
    st.job += 1;
    st.result = None;
    let job = st.job;
    let cancel = reader_core::CancelToken::new();
    if let Some(old) = st.cancel.replace(cancel.clone()) {
        old.cancel();
    }
    let (tx, rx) = channel();
    st.rx = Some(rx);
    crate::background::spawn("compress", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Edit);
            let r = compress(doc, &path, level, target, job, &cancel);
            let _ = tx.send((job, r));
            crate::boot::wake();
        })
        .expect("spawn compress");
}

/// Write `doc` reduced to a file beside `path`, checked to open with every page: at `level`, or
/// for `TARGET` the finest copy under `target` bytes.
fn compress(doc: EditDoc, path: &Path, level: usize, target: u64, job: u64, cancel: &reader_core::CancelToken) -> Result<Compressed, String> {
    use edit::compress::Failed;
    // A random name beside the file (the save renames over it): nothing can be planted there ahead.
    let temp = crate::files::temp_beside(path, &format!("compress{job}"));
    let made = match level {
        TARGET => crate::files::reduce_to_target(&doc, target, &temp, cancel).map(|t| (t.reduced, Some((t.target_bytes, t.met)))),
        _ => crate::files::reduce(&doc, edit::compress::Level::ALL[level], &temp, cancel).map(|r| (r, None)),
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

/// Results from the compress worker. True when the dialog changed.
pub fn poll(s: &mut App) -> bool {
    let st = &mut s.edit.dc;
    let Some(rx) = &st.rx else { return false };
    let mut changed = false;
    while let Ok((job, r)) = rx.try_recv() {
        // A stale copy is dropped, and so removed, here.
        if job == st.job && st.open == Some(Which::Reduce) {
            st.result = Some(r);
            changed = true;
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
    match n {
        n if n >= 1 << 20 => t::size_mb(reader_i18n::decimal(n as f64 / (1 << 20) as f64, 1)),
        n if n >= 1 << 10 => t::size_kb((n as f64 / 1024.0).round()),
        n => t::size_bytes(n),
    }
}

fn compress_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let what = [t::reduce_lossless_about(), t::reduce_balanced_about(), t::reduce_smallest_about(), t::reduce_target_about()][st.level];
    let pick = SegmentedControl::new(&levels(), Some(st.level)).width(Some(448.0)).label(t::reduce_compression()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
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
    let mut body = col().w_full().px(16.0).gap(10.0).child(pick.build(k).key("compress-level")).child(text(what).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    if st.level == TARGET {
        body = body.child(target_row(st, k));
        if st.other_bad {
            body = body.child(crate::chrome::inline_error("reduce-other-error", t::reduce_target_invalid().into(), k).w_full());
        }
    }
    body = body.child(text(outcome).font(k.ty.ui_medium.features(crate::chrome::TNUM)).color(if ready { k.c.text_base } else { k.c.text_muted }).wrap().w_full().key("compress-size"));
    // A signed file's copy keeps no signature (it's a rewrite): said where the outcome is, not as
    // another dialog, since Save copy leaves the signed file as it is.
    if st.signed {
        body = body.child(text(t::reduce_signed()).font(k.ty.small).color(k.c.warning.fg).wrap().w_full().key("reduce-signed"));
    }
    if s.tab().is_some_and(|t| t.edit.dirty()) {
        body = body.child(text(t::reduce_unsaved_kept()).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    }
    // Working out the size: busy. No smaller copy to save: no button.
    let working = st.result.is_none();
    let actions = actions(k)
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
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

/// The document saved with password `pw` (none: removed) where it is. In the browser a file
/// opened has nowhere to be written back (files.rs): it asks where first, as Save does.
fn write_protected(s: &mut App, pw: Option<String>, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if crate::files::has_place(&tab.path) {
        let path = tab.path.clone();
        return write_protected_to(s, pw, path);
    }
    let (id, name) = (tab.id, tab.path.file_name().map(|n| crate::files::pdf_file_name(&n.to_string_lossy())));
    let options = FileDialogOptions { title: t::save_as_title().into(), file_name: name, ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| {
        if s.tab().is_some_and(|t| t.id == id) {
            write_protected_to(s, pw, crate::files::path_of(&target));
        }
    });
}

fn write_protected_to(s: &mut App, pw: Option<String>, path: PathBuf) {
    let i = s.active;
    let in_place = s.tab().is_some_and(|t| t.path == path);
    super::forms::commit(s);
    let Some(ed) = super::editor(s) else { return };
    let o = SaveOptions { mode: SaveMode::Rewrite, encrypt: pw.as_deref().map(encryption), ..Default::default() };
    let t0 = rune::time::now();
    // Through `files`, as every save: in the browser the file is held in the page.
    let r = crate::files::save_doc(&ed.doc, &path, in_place, &o).map_err(|e| e.to_string()).and_then(|_| crate::files::open_document(&path, pw.as_deref()).map_err(t::result_doesnt_open));
    match r {
        Ok(_) => {
            if s.trace {
                eprintln!("trace: {:>7.1} ms saved {} ({}) in {:.1} ms", crate::app::process_ms(), path.display(), if pw.is_some() { "encrypted" } else { "password removed" }, t0.elapsed().as_secs_f32() * 1000.0);
            }
            set_password(&path, pw);
            close(s);
            crate::recovery::saved(s, i);
            super::reopen(s, i, path);
        }
        Err(e) => s.edit.dc.error = Some(t::not_saved(e)),
    }
}

fn encrypt(s: &mut App, tx: &mut Tx) {
    let (a, b) = (s.edit.dc.pw.text.clone(), s.edit.dc.pw2.text.clone());
    if a.is_empty() {
        s.edit.dc.error = Some(t::password_needed().into());
    } else if a != b {
        s.edit.dc.error = Some(t::passwords_differ().into());
    } else {
        write_protected(s, Some(a), tx);
    }
}

fn secure(edit: &TextEdit, key: &str, label: &str, pick: fn(&mut App) -> &mut TextEdit, k: &Kit) -> El {
    TextInput::new(edit).secure().label(label).width(None).on_edit(pick).on_change(|s: &mut App, _tx: &mut Tx| s.edit.dc.error = None).on_submit(encrypt).build(k).key(key.to_string())
}

fn encrypt_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let mut body = col()
        .w_full()
        .px(16.0)
        .gap(12.0)
        .child(Field::new().label(t::password()).control(secure(&st.pw, "doc-pw", t::password(), |s| &mut s.edit.dc.pw, k)).build(k))
        .child(Field::new().label(t::password_verify()).control(secure(&st.pw2, "doc-pw2", t::password_verify(), |s| &mut s.edit.dc.pw2, k)).build(k));
    if let Some(e) = &st.error {
        body = body.child(crate::chrome::inline_error("doc-error", e.clone(), k).w_full());
    }
    let mut actions = actions(k);
    // An encrypted file's dialog is Password: a new one, or none.
    if encrypted(s) {
        actions = actions.child(Button::new(t::password_remove()).variant(ButtonVariant::Outline).on_press(|s: &mut App, tx: &mut Tx| write_protected(s, None, tx)).build(k).key("decrypt-ok")).child(el().grow(1.0));
    }
    let label = if encrypted(s) { t::password_change() } else { t::encrypt_button() };
    let actions = actions
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
        .child(Button::new(label).variant(ButtonVariant::Submit).on_press(encrypt).build(k).key("encrypt-ok"));
    d.child(body).child(actions)
}

// ---- Properties ----

const FIELDS: [(Msg, &str); 4] = [(msg::META_TITLE, "title"), (msg::META_AUTHOR, "author"), (msg::META_SUBJECT, "subject"), (msg::META_KEYWORDS, "keywords")];

fn apply_properties(s: &mut App) {
    let st = &s.edit.dc;
    let mut changes: Vec<(String, Option<String>)> = Vec::new();
    for (i, (_, key)) in FIELDS.iter().enumerate() {
        let v = st.fields[i].text.trim().to_string();
        if v != st.before[i] {
            changes.push((key.to_string(), (!v.is_empty()).then_some(v)));
        }
    }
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

fn properties_dialog(s: &App, k: &Kit, d: Dialog) -> Dialog {
    let st = &s.edit.dc;
    let mut body = col().w_full().px(16.0).gap(12.0);
    for (i, (label, key)) in FIELDS.iter().enumerate() {
        let pick: fn(&mut App) -> &mut TextEdit = match i {
            0 => |s| &mut s.edit.dc.fields[0],
            1 => |s| &mut s.edit.dc.fields[1],
            2 => |s| &mut s.edit.dc.fields[2],
            _ => |s| &mut s.edit.dc.fields[3],
        };
        let input = TextInput::new(&st.fields[i]).label(label.text()).width(None).on_edit(pick).on_submit(|s: &mut App, _tx: &mut Tx| apply_properties(s)).build(k).key(format!("doc-{key}"));
        body = body.child(Field::new().label(label.text()).control(input).build(k));
    }
    // What the file says about itself, not edited here.
    let m = st.meta.clone().unwrap_or_default();
    let tab = s.tab();
    let mut facts: Vec<(&str, String)> = Vec::new();
    if let Some(v) = m.creator.filter(|v| !v.is_empty()) {
        facts.push((t::meta_application(), v));
    }
    if let Some(v) = m.producer.filter(|v| !v.is_empty()) {
        facts.push((t::meta_producer(), v));
    }
    if let Some(v) = m.creation_date {
        facts.push((t::meta_created(), date_text(&v)));
    }
    if let Some(v) = m.modification_date {
        facts.push((t::meta_modified(), date_text(&v)));
    }
    if let Some(doc) = tab.and_then(|t| t.doc.as_ref()) {
        facts.push((t::pages(), doc.page_count().to_string()));
        facts.push((t::meta_pdf_version(), doc.info().pdf_version));
    }
    if let Some(m) = tab.and_then(|t| std::fs::metadata(&t.path).ok()) {
        facts.push((t::meta_size(), size_text(m.len())));
    }
    facts.push((t::password(), if encrypted(s) { t::meta_password_yes().into() } else { t::meta_password_none().into() }));
    let mut grid = col().w_full().gap(4.0).pt(4.0).key("doc-facts");
    for (label, value) in facts {
        grid = grid.child(row().w_full().gap(12.0).child(text(label).font(k.ty.small).color(k.c.text_muted).w(96.0)).child(text(value).font(k.ty.small).color(k.c.text_base).wrap().grow(1.0).min_w(0.0)));
    }
    body = body.child(grid);
    let actions = actions(k)
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("doc-cancel"))
        .child(Button::new(t::apply()).variant(ButtonVariant::Submit).on_press(apply_properties).build(k).key("properties-ok"));
    d.child(body).child(actions)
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
    let card = col()
        .key("open-password-dialog")
        .role("dialog")
        .label(title.clone())
        .description(about.clone())
        .w(340.0)
        .px(24.0)
        .pt(28.0)
        .pb(20.0)
        .items_center()
        .radius(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(el().size(44.0, 44.0).radius(12.0).fill(c.layer_02).center().child(rune::icon(glyph, 22.0).color(c.icon_base)))
        .child(text(title).font(TextStyle { size: 17.0, weight: 650.0, ..k.ty.ui_medium }.lh(22.0)).color(c.text_strong).wrap().align(rune::Align::Center).w_full().mt(14.0))
        .child(text(about).font(k.ty.ui.lh(20.0)).color(c.text_muted).wrap().align(rune::Align::Center).w_full().mt(6.0))
        .child(field.mt(20.0))
        // Its line is kept free, so saying a password didn't work moves nothing.
        .child(row().w_full().h(18.0).mt(6.0).justify_center().children(a.wrong.then(|| text(t::password_didnt_work()).font(k.ty.ui).color(c.danger.fg).align(rune::Align::Center).role("alert").key("open-pw-wrong"))))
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
    let d = |title: String, desc: &str| Dialog::new("document", title).close_button(false).description(desc.to_string()).width(440.0).fit().open(true).on_close(close);
    let d = match which {
        // Wider for the four choices and Target size's sizes beside its field.
        Which::Reduce => compress_dialog(s, k, d(t::reduce_title().into(), &t::reduce_about(&name)).width(480.0)),
        Which::Encrypt if encrypted(s) => encrypt_dialog(s, k, d(t::password().into(), &t::password_dialog_about(&name))),
        Which::Encrypt => encrypt_dialog(s, k, d(t::encrypt_title(&name), t::encrypt_about())),
        Which::Properties => properties_dialog(s, k, d(t::properties_title().into(), &name)),
    };
    d.build(k, layer);
}
