//! A plugin's proposed effects are a preview until the person accepts them. Committing edits,
//! a vector recipe and metadata is one grouped operation (one undo step) on the current
//! document. Navigation, page images and OCR only run from their own gesture and can be
//! cancelled. Every action rechecks the plugin generation and the document revision/page.

use super::{Entry, Target};
use crate::app::App;
use reader_core::CancelToken;
use reader_i18n::t;
use reader_plugins::{Capability, Effects};
use rune::{El, FileDialogOptions, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// The widest a control column grows: the signature pad's width.
const MAX_W: f32 = 448.0;
const IMAGE: u8 = 1;
const OCR: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoteKind {
    Stale,
    Failed,
    ImageFailed,
    OcrFailed,
}

#[derive(Clone, Copy)]
struct Note {
    serial: u64,
    kind: NoteKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Image,
    Ocr,
}

enum JobResult {
    Done,
    Image(Vec<u8>),
    Cancelled,
    Failed,
}

struct Job {
    serial: u64,
    kind: JobKind,
    revision: String,
    document: Option<super::DocumentKey>,
    page: usize,
    cancel: CancelToken,
    rx: Receiver<JobResult>,
    #[cfg(not(target_arch = "wasm32"))]
    dest: Option<crate::files::Target>,
}

#[derive(Default)]
struct TargetState {
    note: Option<Note>,
    job: Option<Job>,
    /// Effects already delivered for one frame serial, so a finished image/OCR proposal does
    /// not offer itself again without a new plugin run.
    consumed: Option<(u64, u8)>,
    /// A page/revision snapshot captured for a plugin without `document.read`, whose event has
    /// no host context: it still cannot be applied after the document moved on.
    fallback: Option<(u64, Context)>,
}

static STATES: Mutex<BTreeMap<u64, TargetState>> = Mutex::new(BTreeMap::new());

fn states() -> std::sync::MutexGuard<'static, BTreeMap<u64, TargetState>> {
    STATES.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Context {
    revision: String,
    page: usize,
    width: Option<f64>,
    height: Option<f64>,
}

fn context(entry: &Entry) -> Option<Context> {
    let object = entry.context.as_object()?;
    let revision = object.get("revision")?.as_str()?.to_owned();
    if revision.is_empty() {
        return None;
    }
    let page = usize::try_from(object.get("page")?.as_u64()?).ok()?.checked_sub(1)?;
    let width = object.get("width").and_then(|v| v.as_f64());
    let height = object.get("height").and_then(|v| v.as_f64());
    Some(Context {
        revision,
        page,
        width,
        height,
    })
}

/// The proposal belongs to the current document, revision and page orientation/size. A rotation
/// or page edit changes both the revision and the displayed size; checking both also catches a
/// page that changed without advancing the editor's revision.
fn generation(s: &App, entry: &Entry, ctx: &Context) -> bool {
    if super::current(s) != entry.document {
        return false;
    }
    let Some(tab) = s.tab() else { return false };
    if tab.edit.rev().to_string() != ctx.revision {
        return false;
    }
    let Some(doc) = tab.doc.as_ref() else { return false };
    if ctx.page >= doc.page_count() || ctx.page != tab.view.current_page(tab.view.viewport) {
        return false;
    }
    let Ok(size) = doc.page_size(ctx.page) else {
        return false;
    };
    if let Some(width) = ctx.width
        && (f64::from(size.w) - width).abs() > 0.05
    {
        return false;
    }
    if let Some(height) = ctx.height
        && (f64::from(size.h) - height).abs() > 0.05
    {
        return false;
    }
    true
}

fn live_context(s: &App) -> Option<Context> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    let page = tab.view.current_page(tab.view.viewport);
    let size = doc.page_size(page).ok()?;
    Some(Context {
        revision: tab.edit.rev().to_string(),
        page,
        width: Some(f64::from(size.w)),
        height: Some(f64::from(size.h)),
    })
}

/// The event's host context, or for a plugin without `document.read` the snapshot captured the
/// first time this frame was shown. Later page/document changes leave that snapshot behind.
fn context_for(s: &App, entry: &Entry) -> Option<Context> {
    if let Some(ctx) = context(entry) {
        return Some(ctx);
    }
    let mut map = states();
    let state = map.entry(entry.target.0).or_default();
    normalise(state, entry.serial);
    if let Some((_, ctx)) = state.fallback.as_ref().filter(|(serial, _)| *serial == entry.serial) {
        return Some(ctx.clone());
    }
    let ctx = live_context(s)?;
    state.fallback = Some((entry.serial, ctx.clone()));
    Some(ctx)
}

fn commit_flags(entry: &Entry, effects: &Effects) -> (bool, bool, bool) {
    let m = &entry.package.manifest;
    let edits = m.has(Capability::DocumentEdit) && !effects.edits.is_empty();
    let vector = m.has(Capability::VectorRecipe) && effects.vector.as_ref().is_some_and(|v| !v.is_null());
    let metadata = m.has(Capability::MetadataPropose) && effects.metadata.as_ref().is_some_and(|v| !v.is_null());
    (edits, vector, metadata)
}

fn navigate_effect<'a>(entry: &Entry, effects: &'a Effects) -> Option<&'a str> {
    if entry.package.manifest.has(Capability::LinksResolve) {
        effects.navigate.as_deref()
    } else {
        None
    }
}

fn image_effect(entry: &Entry, effects: &Effects) -> bool {
    entry.package.manifest.has(Capability::ExportImage) && effects.image
}

fn ocr_effect(entry: &Entry, effects: &Effects) -> bool {
    entry.package.manifest.has(Capability::OcrRequest) && effects.ocr
}

fn any_effect(entry: &Entry, effects: &Effects) -> bool {
    let (edits, vector, metadata) = commit_flags(entry, effects);
    edits
        || vector
        || metadata
        || navigate_effect(entry, effects).is_some()
        || image_effect(entry, effects)
        || ocr_effect(entry, effects)
}

fn cancel_job(state: &mut TargetState) {
    if let Some(job) = state.job.take() {
        job.cancel.cancel();
    }
    state.note = None;
}

pub(super) fn retire(target: Target) {
    if let Some(mut state) = states().remove(&target.0) {
        cancel_job(&mut state);
    }
}

fn normalise(state: &mut TargetState, serial: u64) {
    if state.note.is_some_and(|n| n.serial != serial) {
        state.note = None;
    }
    if state.consumed.is_some_and(|(s, _)| s != serial) {
        state.consumed = None;
    }
    if state.fallback.as_ref().is_some_and(|(s, _)| *s != serial) {
        state.fallback = None;
    }
}

fn consumed_mask(state: &TargetState, serial: u64) -> u8 {
    state.consumed.filter(|(s, _)| *s == serial).map_or(0, |(_, mask)| mask)
}

/// Drop state for entries that are gone/changed and cancel work that no longer belongs to the
/// current plugin run, document or revision.
fn prune(s: &App, states: &mut BTreeMap<u64, TargetState>) {
    let doc = super::current(s);
    let revision = s.tab().map(|tab| tab.edit.rev().to_string());
    let page = s.tab().map(|tab| tab.view.current_page(tab.view.viewport));
    let live: BTreeMap<u64, (u64, bool)> = s
        .plugins
        .entries
        .iter()
        .filter(|entry| entry.enabled && entry.fault.is_none())
        .map(|entry| (entry.target.0, (entry.serial, entry.busy())))
        .collect();
    for (key, state) in states.iter_mut() {
        let Some(&(serial, busy)) = live.get(key) else {
            cancel_job(state);
            continue;
        };
        let stale_job = state.job.as_ref().is_some_and(|job| {
            busy || job.serial != serial
                || job.document != doc
                || revision.as_deref() != Some(job.revision.as_str())
                || page != Some(job.page)
        });
        if stale_job {
            cancel_job(state);
        }
        normalise(state, serial);
    }
    states.retain(|key, state| {
        live.contains_key(key)
            && (state.note.is_some() || state.job.is_some() || state.consumed.is_some() || state.fallback.is_some())
    });
}

fn settle_job(state: &mut TargetState) {
    let Some(job) = state.job.as_ref() else { return };
    let result = match job.rx.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(JobResult::Failed),
    };
    let Some(result) = result else { return };
    let Some(job) = state.job.take() else { return };
    let (serial, kind) = (job.serial, job.kind);
    match result {
        JobResult::Done => {
            let bit = if kind == JobKind::Image { IMAGE } else { OCR };
            let previous = consumed_mask(state, serial);
            state.consumed = Some((serial, previous | bit));
            state.note = None;
        }
        JobResult::Image(bytes) => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if !job.cancel.is_cancelled() {
                    let ok = job
                        .dest
                        .as_ref()
                        .is_some_and(|dest| crate::files::write(dest, &bytes).is_ok());
                    if ok {
                        let previous = consumed_mask(state, serial);
                        state.consumed = Some((serial, previous | IMAGE));
                        state.note = None;
                    } else {
                        state.note = Some(Note {
                            serial,
                            kind: NoteKind::ImageFailed,
                        });
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (job, bytes);
            }
        }
        JobResult::Failed => {
            let kind = if kind == JobKind::Image {
                NoteKind::ImageFailed
            } else {
                NoteKind::OcrFailed
            };
            state.note = Some(Note { serial, kind });
        }
        JobResult::Cancelled => state.note = None,
    }
}

fn set_note(target: Target, serial: u64, kind: NoteKind) {
    let mut map = states();
    let state = map.entry(target.0).or_default();
    state.note = Some(Note { serial, kind });
}

fn clear_note(target: Target, serial: u64) {
    let mut map = states();
    if let Some(state) = map.get_mut(&target.0)
        && state.note.is_some_and(|n| n.serial == serial)
    {
        state.note = None;
    }
}

fn note_key(prefix: &str, kind: NoteKind) -> String {
    let suffix = match kind {
        NoteKind::Stale => "stale",
        NoteKind::Failed => "failed",
        NoteKind::ImageFailed => "image-failed",
        NoteKind::OcrFailed => "ocr-failed",
    };
    format!("{prefix}-{suffix}")
}

fn note_text(kind: NoteKind) -> &'static str {
    match kind {
        NoteKind::Stale => t::plugins_stale(),
        NoteKind::Failed => t::plugins_failed(),
        NoteKind::ImageFailed => t::plugins_image_failed(),
        NoteKind::OcrFailed => t::plugins_ocr_failed(),
    }
}

/// Whether this entry has a proposal or an action the delivery controls need to show.
pub(super) fn present(s: &App, i: usize) -> bool {
    let Some(entry) = s.plugins.entries.get(i) else {
        return false;
    };
    if !entry.enabled || entry.fault.is_some() || entry.busy() {
        return false;
    }
    let Some(frame) = entry.frame.as_ref() else {
        return false;
    };
    if !any_effect(entry, &frame.effects) {
        return false;
    }
    let mask = {
        let mut map = states();
        prune(s, &mut map);
        let state = map.entry(entry.target.0).or_default();
        normalise(state, entry.serial);
        settle_job(state);
        consumed_mask(state, entry.serial)
    };
    let effects = &frame.effects;
    let (edits, vector, metadata) = commit_flags(entry, effects);
    if edits || vector || metadata {
        return true;
    }
    if navigate_effect(entry, effects).is_some() {
        return true;
    }
    if image_effect(entry, effects) && mask & IMAGE == 0 {
        return true;
    }
    if ocr_effect(entry, effects) && mask & OCR == 0 {
        return true;
    }
    false
}

/// The proposal's controls: Apply changes for edits/vector/metadata as one undo step, Go to page,
/// Save image…, Recognize text and Cancel. The page's revision is checked when built and again
/// on every gesture.
pub(super) fn controls(s: &App, i: usize, k: &Kit) -> El {
    let Some(entry) = s.plugins.entries.get(i) else {
        return col();
    };
    if !entry.enabled || entry.fault.is_some() || entry.busy() {
        return col();
    }
    let Some(frame) = entry.frame.as_ref() else {
        return col();
    };
    let effects = &frame.effects;
    if !any_effect(entry, effects) {
        return col();
    }
    let target = entry.target;
    let serial = entry.serial;
    let id = entry.package.manifest.id.clone();
    let prefix = format!("plugin-effects-{id}");
    let mut map = states();
    prune(s, &mut map);
    let state = map.entry(target.0).or_default();
    normalise(state, serial);
    settle_job(state);
    let note = state.note.filter(|n| n.serial == serial);
    let job_kind = state.job.as_ref().map(|job| job.kind);
    let mask = consumed_mask(state, serial);
    let ctx = if let Some(ctx) = context(entry) {
        Some(ctx)
    } else {
        if state.fallback.as_ref().is_none_or(|(s, _)| *s != serial) {
            state.fallback = live_context(s).map(|ctx| (serial, ctx));
        }
        state
            .fallback
            .as_ref()
            .filter(|(s, _)| *s == serial)
            .map(|(_, ctx)| ctx.clone())
    };
    drop(map);

    let (edits, vector, metadata) = commit_flags(entry, effects);
    let has_commit = edits || vector || metadata;
    let nav = navigate_effect(entry, effects);
    let image = image_effect(entry, effects) && mask & IMAGE == 0;
    let ocr = ocr_effect(entry, effects) && mask & OCR == 0;
    if !has_commit && nav.is_none() && !image && !ocr && job_kind.is_none() {
        return col();
    }
    let stale = ctx.as_ref().is_none_or(|ctx| !generation(s, entry, ctx));
    let mut children = Vec::new();
    if stale {
        children.push(
            row()
                .key(format!("{prefix}-stale"))
                .role("status")
                .w_full()
                .max_w(MAX_W)
                .child(
                    text(t::plugins_stale())
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    let mut buttons = Vec::new();
    if !stale {
        if let Some(kind) = job_kind {
            let (label, key) = match kind {
                JobKind::Image => (t::plugins_image(), format!("{prefix}-image")),
                JobKind::Ocr => (t::plugins_ocr(), format!("{prefix}-ocr")),
            };
            buttons.push(
                crate::chrome::busy_button(label, true, ButtonVariant::Neutral, k)
                    .on_press(|_s: &mut App, _tx: &mut Tx| {})
                    .build(k)
                    .key(key)
                    .max_w(MAX_W)
                    .shrink()
                    .min_w(0.0),
            );
        } else {
            if has_commit {
                let press_serial = serial;
                buttons.push(
                    Button::new(t::plugins_apply())
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            if let Some(i) = target.index(s)
                                && s.plugins.entries[i].serial == press_serial
                            {
                                commit(s, i, Some(press_serial), tx);
                            }
                        })
                        .build(k)
                        .key(format!("{prefix}-apply"))
                        .max_w(MAX_W)
                        .shrink()
                        .min_w(0.0),
                );
            }
            if nav.is_some() {
                let press_serial = serial;
                buttons.push(
                    Button::new(t::plugins_go())
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut App, _tx: &mut Tx| {
                            if let Some(i) = target.index(s)
                                && s.plugins.entries[i].serial == press_serial
                            {
                                navigate(s, target, i, press_serial);
                            }
                        })
                        .build(k)
                        .key(format!("{prefix}-go"))
                        .max_w(MAX_W)
                        .shrink()
                        .min_w(0.0),
                );
            }
            if image {
                let press_serial = serial;
                buttons.push(
                    Button::new(t::plugins_image())
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            if let Some(i) = target.index(s)
                                && s.plugins.entries[i].serial == press_serial
                            {
                                save_image(s, target, i, press_serial, tx);
                            }
                        })
                        .build(k)
                        .key(format!("{prefix}-image"))
                        .max_w(MAX_W)
                        .shrink()
                        .min_w(0.0),
                );
            }
            if ocr {
                let press_serial = serial;
                buttons.push(
                    Button::new(t::plugins_ocr())
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut App, _tx: &mut Tx| {
                            if let Some(i) = target.index(s)
                                && s.plugins.entries[i].serial == press_serial
                            {
                                recognize(s, target, i, press_serial);
                            }
                        })
                        .build(k)
                        .key(format!("{prefix}-ocr"))
                        .max_w(MAX_W)
                        .shrink()
                        .min_w(0.0),
                );
            }
        }
    }
    let press_serial = serial;
    buttons.push(
        Button::new(t::plugins_cancel())
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Regular)
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                if let Some(i) = target.index(s)
                    && s.plugins.entries[i].serial == press_serial
                {
                    dismiss(s, target, i);
                }
            })
            .build(k)
            .key(format!("{prefix}-cancel"))
            .max_w(MAX_W)
            .shrink()
            .min_w(0.0),
    );
    if !buttons.is_empty() {
        children.push(
            row()
                .key(format!("{prefix}-actions"))
                .w_full()
                .max_w(MAX_W)
                .gap(8.0)
                .flex_wrap()
                .children(buttons),
        );
    }
    if !stale && let Some(note) = note {
        children
            .push(crate::chrome::inline_error(&note_key(&prefix, note.kind), note_text(note.kind).into(), k).w_full());
    }
    col()
        .key(format!("{prefix}-controls"))
        .w_full()
        .max_w(MAX_W)
        .gap(10.0)
        .children(children)
}

/// Commit edits, a vector recipe and metadata as one operation on the current document.
pub(super) fn apply(s: &mut App, i: usize, tx: &mut Tx) {
    commit(s, i, None, tx);
}

fn commit(s: &mut App, i: usize, expected_serial: Option<u64>, _tx: &mut Tx) {
    let (target, serial, page, edits, vector, metadata) = {
        let Some(entry) = s.plugins.entries.get(i) else { return };
        if !entry.enabled || entry.fault.is_some() || entry.busy() {
            return;
        }
        if expected_serial.is_some_and(|serial| entry.serial != serial) {
            return;
        }
        let Some(frame) = entry.frame.as_ref() else { return };
        let effects = &frame.effects;
        let (edits, vector, metadata) = commit_flags(entry, effects);
        if !edits && !vector && !metadata {
            return;
        }
        let manifest = &entry.package.manifest;
        let denied = (!effects.edits.is_empty() && !manifest.has(Capability::DocumentEdit))
            || (effects.vector.as_ref().is_some_and(|v| !v.is_null()) && !manifest.has(Capability::VectorRecipe))
            || (effects.metadata.as_ref().is_some_and(|v| !v.is_null()) && !manifest.has(Capability::MetadataPropose));
        let (target, serial) = (entry.target, entry.serial);
        let Some(ctx) = context_for(s, entry) else {
            set_note(target, serial, NoteKind::Stale);
            return;
        };
        if !generation(s, entry, &ctx) {
            set_note(target, serial, NoteKind::Stale);
            return;
        }
        if denied {
            set_note(target, serial, NoteKind::Failed);
            return;
        }
        (
            target,
            serial,
            ctx.page,
            if edits { effects.edits.clone() } else { Vec::new() },
            if vector { effects.vector.clone() } else { None },
            if metadata { effects.metadata.clone() } else { None },
        )
    };
    let Some(doc) = s.tab().and_then(|tab| tab.doc.clone()) else {
        return;
    };
    let op = match reader_ops::edit::plugin::apply(&doc, page, &edits, vector.as_ref(), metadata.as_ref()) {
        Ok(op) => op,
        Err(_) => {
            set_note(target, serial, NoteKind::Failed);
            return;
        }
    };
    if crate::edit::apply(s, op).is_some() {
        if let Some(entry) = s.plugins.entries.get_mut(i)
            && entry.target == target
            && let Some(frame) = &mut entry.frame
        {
            frame.effects = Effects::default();
        }
        let mut map = states();
        if let Some(state) = map.get_mut(&target.0) {
            cancel_job(state);
            state.note = None;
            state.consumed = None;
            state.fallback = None;
        }
    } else {
        set_note(target, serial, NoteKind::Failed);
    }
}

fn navigate(s: &mut App, target: Target, i: usize, serial: u64) {
    let page = {
        let Some(entry) = s.plugins.entries.get(i) else { return };
        if !entry.enabled || entry.fault.is_some() || entry.busy() {
            return;
        }
        let Some(frame) = entry.frame.as_ref() else { return };
        let Some(anchor) = navigate_effect(entry, &frame.effects).map(str::to_owned) else {
            return;
        };
        let Some(ctx) = context_for(s, entry) else {
            set_note(target, serial, NoteKind::Stale);
            return;
        };
        if !generation(s, entry, &ctx) {
            set_note(target, serial, NoteKind::Stale);
            return;
        }
        let Ok(revision) = ctx.revision.parse::<u64>() else {
            set_note(target, serial, NoteKind::Stale);
            return;
        };
        let Some(doc) = s.tab().and_then(|tab| tab.doc.clone()) else {
            return;
        };
        match reader_ops::plugin::resolve(&doc, revision, &anchor) {
            Some(page) => page,
            None => {
                set_note(target, serial, NoteKind::Failed);
                return;
            }
        }
    };
    let reading = crate::reading::active(s);
    crate::nav::jump(s, move |s| {
        if reading {
            crate::reading::go(s, page, None);
        } else {
            s.go_to_page(page, None);
        }
    });
    if let Some(entry) = s.plugins.entries.get_mut(i)
        && entry.target == target
        && let Some(frame) = &mut entry.frame
    {
        frame.effects.navigate = None;
    }
    clear_note(target, serial);
}

fn save_image(s: &mut App, target: Target, i: usize, serial: u64, tx: &mut Tx) {
    let (revision, name) = {
        let Some(entry) = s.plugins.entries.get(i) else { return };
        if !entry.enabled || entry.fault.is_some() || entry.busy() {
            return;
        }
        let Some(frame) = entry.frame.as_ref() else { return };
        if !image_effect(entry, &frame.effects) {
            return;
        }
        let Some(ctx) = context_for(s, entry) else {
            set_note(target, serial, NoteKind::Stale);
            return;
        };
        if !generation(s, entry, &ctx) {
            set_note(target, serial, NoteKind::Stale);
            return;
        }
        {
            let mut map = states();
            prune(s, &mut map);
            let state = map.entry(target.0).or_default();
            if state.job.is_some() {
                return;
            }
            state.note = None;
        }
        let title = s.tab().map(|tab| tab.title.clone()).unwrap_or_default();
        let stem = std::path::Path::new(&title)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("page");
        let name = format!("{stem}-{}.png", ctx.page + 1);
        (ctx.revision, name)
    };
    let options = FileDialogOptions {
        title: t::plugins_image().trim_end_matches('…').trim_end().to_owned(),
        file_name: Some(name),
        ..Default::default()
    }
    .filter("PNG", &["png"]);
    crate::files::ask_save(tx, options, move |s, dest, _tx| {
        let Some(i) = target.index(s) else { return };
        let (page, document, revision) = {
            let Some(entry) = s.plugins.entries.get(i) else { return };
            if !entry.enabled || entry.fault.is_some() || entry.busy() || entry.serial != serial {
                return;
            }
            let Some(frame) = entry.frame.as_ref() else { return };
            if !image_effect(entry, &frame.effects) {
                return;
            }
            let Some(ctx) = context_for(s, entry) else {
                set_note(target, serial, NoteKind::Stale);
                return;
            };
            if !generation(s, entry, &ctx) || ctx.revision != revision {
                set_note(target, serial, NoteKind::Stale);
                return;
            }
            let Some(doc) = s.tab().and_then(|tab| tab.doc.clone()) else {
                return;
            };
            (ctx.page, doc, ctx.revision)
        };
        let document_key = super::current(s);
        start_image(target, serial, document_key, revision, page, document, dest);
    });
}

fn start_image(
    target: Target,
    serial: u64,
    document: Option<super::DocumentKey>,
    revision: String,
    page: usize,
    doc: reader_core::Document,
    dest: crate::files::Target,
) {
    let cancel = CancelToken::new();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (tx, rx) = channel();
        {
            let mut map = states();
            let state = map.entry(target.0).or_default();
            if state.job.is_some() {
                return;
            }
            state.note = None;
            state.job = Some(Job {
                serial,
                kind: JobKind::Image,
                revision,
                document,
                page,
                cancel: cancel.clone(),
                rx,
                dest: Some(dest),
            });
        }
        let spawned = crate::background::spawn("plugin-image", move || {
            let result = match reader_export::images::render_page_image(
                &doc,
                page,
                150.0,
                None,
                reader_export::images::PageImageFormat::Png,
                100,
                &cancel,
            ) {
                Ok((bytes, _, _)) => {
                    if cancel.is_cancelled() {
                        JobResult::Cancelled
                    } else {
                        JobResult::Image(bytes)
                    }
                }
                Err(e) if e.kind == reader_core::ErrorKind::Cancelled || cancel.is_cancelled() => JobResult::Cancelled,
                Err(_) => JobResult::Failed,
            };
            let _ = tx.send(result);
            crate::ocr::wake();
        });
        if spawned.is_err() {
            let mut map = states();
            if let Some(state) = map.get_mut(&target.0) {
                state.job = None;
                state.note = Some(Note {
                    serial,
                    kind: NoteKind::ImageFailed,
                });
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (document, revision);
        let result = match reader_export::images::render_page_image(
            &doc,
            page,
            150.0,
            None,
            reader_export::images::PageImageFormat::Png,
            100,
            &cancel,
        ) {
            Ok((bytes, _, _)) => {
                if cancel.is_cancelled() {
                    JobResult::Cancelled
                } else {
                    match crate::files::write(&dest, &bytes) {
                        Ok(()) => JobResult::Done,
                        Err(_) => JobResult::Failed,
                    }
                }
            }
            Err(e) if e.kind == reader_core::ErrorKind::Cancelled || cancel.is_cancelled() => JobResult::Cancelled,
            Err(_) => JobResult::Failed,
        };
        finish_direct(target, serial, JobKind::Image, result);
    }
}

fn recognize(s: &mut App, target: Target, i: usize, serial: u64) {
    let (page, document_key, revision, doc, recognizer) = {
        let Some(entry) = s.plugins.entries.get(i) else { return };
        if !entry.enabled || entry.fault.is_some() || entry.busy() {
            return;
        }
        let Some(frame) = entry.frame.as_ref() else { return };
        if !ocr_effect(entry, &frame.effects) {
            return;
        }
        let Some(ctx) = context_for(s, entry) else {
            set_note(target, serial, NoteKind::Stale);
            return;
        };
        if !generation(s, entry, &ctx) {
            set_note(target, serial, NoteKind::Stale);
            return;
        }
        let Some(doc) = s.tab().and_then(|tab| tab.doc.clone()) else {
            return;
        };
        {
            let mut map = states();
            prune(s, &mut map);
            if map.get(&target.0).is_some_and(|state| state.job.is_some()) {
                return;
            }
        }
        (ctx.page, super::current(s), ctx.revision, doc, s.ocr.recognizer())
    };
    let cancel = CancelToken::new();
    let (tx, rx) = channel();
    {
        let mut map = states();
        let state = map.entry(target.0).or_default();
        if state.job.is_some() {
            return;
        }
        state.note = None;
        state.job = Some(Job {
            serial,
            kind: JobKind::Ocr,
            revision,
            document: document_key,
            page,
            cancel: cancel.clone(),
            rx,
            #[cfg(not(target_arch = "wasm32"))]
            dest: None,
        });
    }
    let spawned = crate::background::spawn("plugin-ocr", move || {
        recognizer.recognize(&doc, page, &cancel);
        let result = if cancel.is_cancelled() {
            JobResult::Cancelled
        } else if doc.ocr_page(page).is_some() {
            JobResult::Done
        } else {
            JobResult::Failed
        };
        let _ = tx.send(result);
        crate::ocr::wake();
    });
    if spawned.is_err() {
        let mut map = states();
        if let Some(state) = map.get_mut(&target.0) {
            state.job = None;
            state.note = Some(Note {
                serial,
                kind: NoteKind::OcrFailed,
            });
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn finish_direct(target: Target, serial: u64, kind: JobKind, result: JobResult) {
    let mut map = states();
    let state = map.entry(target.0).or_default();
    match result {
        JobResult::Done => {
            let bit = if kind == JobKind::Image { IMAGE } else { OCR };
            let previous = consumed_mask(state, serial);
            state.consumed = Some((serial, previous | bit));
            state.note = None;
        }
        JobResult::Image(_) => {
            state.note = Some(Note {
                serial,
                kind: NoteKind::ImageFailed,
            });
        }
        JobResult::Failed => {
            let kind = if kind == JobKind::Image {
                NoteKind::ImageFailed
            } else {
                NoteKind::OcrFailed
            };
            state.note = Some(Note { serial, kind });
        }
        JobResult::Cancelled => {}
    }
}

fn dismiss(s: &mut App, target: Target, i: usize) {
    let Some(entry) = s.plugins.entries.get_mut(i) else {
        return;
    };
    if entry.target != target {
        return;
    }
    if let Some(frame) = &mut entry.frame {
        frame.effects = Effects::default();
    }
    let mut map = states();
    if let Some(mut state) = map.remove(&target.0) {
        cancel_job(&mut state);
    }
}
