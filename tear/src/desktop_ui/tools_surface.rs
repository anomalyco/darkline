//! Every tool where a person looks for it, and the start screen's `?tool=` addresses, through the
//! real window: random orders of addresses followed (known and unknown), PDFs, a read-only EPUB,
//! and a file that isn't one opened, Cancel and Esc on the start screen, Start tabs opened and
//! tabs closed, All tools… opened under ⋯ and its tools pressed, tools pinned to the toolbar with
//! Customize toolbar…, and Back/Forward navigation on a read-only EPUB.
//! After every step: the tool asked for before a PDF was open ran once, on the PDF it waited for,
//! and nothing else opened a dialog; the start screen names the job exactly while one waits; the
//! panel lists each command that can run, whole and inside the window; the toolbar's own tools
//! are the default ones and what was pinned, nothing more; and on a read-only EPUB, edit-only and
//! PDF-only tools stay hidden while applicable tools like Back and Forward stay mounted in place
//! (disabled when unavailable) with zero horizontal layout shift as jump history changes.
//!
//! --plant-bug keeps the tool waiting behind the start screen after Cancel, so it runs on the next
//! PDF. By --bug-name: `desktop-ui-tools-surface-bloat` puts All tools in the toolbar unasked,
//! `readonly-toolbar-drops-disabled-nav` drops temporarily disabled tools from a read-only
//! document's toolbar, and `all-tools-empty-columns` widens the All tools popover on an EPUB back
//! to four columns so trailing blank column space appears.

use super::{Desktop, Rt, WINDOW, key, settle};
use crate::common;
use reader_desktop::edit::markup::Tool;
use reader_desktop::rune::{Key, Mods};
use reader_desktop::{commands, nav, task, toolbox, tools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-tools-surface";
const BUG: &str = "desktop-ui-tools-surface-cancel-kept";
const BUG_BLOAT: &str = "desktop-ui-tools-surface-bloat";
const BUG_READONLY_NAV_DROP: &str = "readonly-toolbar-drops-disabled-nav";
const BUG_EMPTY_COLUMNS: &str = super::invariants::BUG_ALL_TOOLS_EMPTY_COLUMNS;

/// Two pages with a form field and a comment, one plain page, no PDF at all, and a read-only EPUB.
const FILES: [&str; 4] = ["form.pdf", "plain.pdf", "notes.pdf", "book.epub"];
const FORM: usize = 0;
const PLAIN: usize = 1;
const BROKEN: usize = 2;
const EPUB: usize = 3;

/// Addresses followed: the site's, other tools', one from a newer or mistyped link.
const SLUGS: [&str; 14] = ["merge", "images-to-pdf", "split", "compress", "sign", "redact", "check-redaction", "edit", "pdf-to-word", "pdf-to-excel", "metadata", "flatten", "booklet", "unknown"];

/// What each command shows when it runs: a page tool's name, else words of the dialog's title.
/// Those that ask the system for a file (Insert, Extract, from images) or change the pages at once
/// are left to other suites.
const SHOWS: [(&str, &str); 22] = [
    ("split", "Split"),
    ("reduce", "Reduce file size"),
    ("sign", "signature"),
    ("redact", "tool: redact"),
    ("edit-text", "tool: edit-text"),
    ("find", "find bar"),
    ("export-word", "Export"),
    ("export-excel", "Export"),
    ("export-markdown", "Export"),
    ("export-images", "images"),
    ("remove-metadata", "Properties"),
    ("flatten-forms-and-markup", "Flatten"),
    ("make-booklet", "Arrange on sheets"),
    ("arrange-on-sheets", "Arrange on sheets"),
    ("encrypt", "Encrypt"),
    ("restrict-permissions", "Encrypt"),
    ("show-fonts", "Properties"),
    ("show-security", "Properties"),
    ("show-size-breakdown", "Reduce file size"),
    ("save-as-pdfa", "PDF/A"),
    ("convert-to-greyscale", "greyscale"),
    ("print-all-tabs", "Print all tabs"),
];

/// Tools pinned in the trials: edit-only, PDF-only, read-only-capable, the panel's own button,
/// and transiently disabled Back/Forward navigation tools.
const PINS: [&str; 6] = ["make-booklet", "export-word", "show-fonts", toolbox::ID, "back", "forward"];
const PIN_BACK: usize = 4;
const PIN_FORWARD: usize = 5;

fn pin_applies_to_epub(id: &str) -> bool {
    matches!(id, "export-word" | "back" | "forward") || id == toolbox::ID
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    /// The address `?tool=<slug>`, as a visit to it starts.
    Visit(usize),
    Open(usize),
    /// The start screen's Cancel, or Esc.
    Cancel { esc: bool },
    NewTab,
    /// The tab in view closed.
    Close,
    /// Two PDFs dropped on the start screen while Merge waits, and the dialog closed again.
    DropToMerge,
    /// All tools… opened from ⋯, then closed.
    Panel { narrow: bool },
    /// All tools…, and this one of `SHOWS` pressed in it.
    Press(usize),
    /// Customize toolbar…, this one of `PINS` added.
    Pin(usize),
    /// Customize toolbar…, Reset to default.
    Reset,
    /// Jump between pages on the read-only EPUB to push onto its navigation history.
    JumpEpub,
    /// Click Back or Forward in the toolbar on the read-only EPUB.
    NavToolbar { forward: bool },
    /// Find form fields on flat forms: 0 toggles a blank off and adds the rest, 1 adds both and
    /// undoes them in one step, 2 checks the no-blanks note fits in each language; temp tabs
    /// restored afterwards.
    FindFields { kind: u8 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TabM {
    /// None: a Start tab.
    file: Option<usize>,
    /// The tool its file couldn't take.
    left: Option<usize>,
    /// Navigation jump history depth (back, forward) for the EPUB tab.
    nav_back: usize,
    nav_forward: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    tabs: Vec<TabM>,
    active: usize,
    waiting: Option<usize>,
    pins: Vec<usize>,
    /// What the last step should have shown.
    shown: Option<Shown>,
    /// The last step opened the panel.
    panel: bool,
}

/// A step's outcome: a command's own surface, or the words that it can't.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Shown {
    Surface(String),
    CantUse,
}

impl Model {
    fn start_view(&self) -> bool {
        self.tabs.get(self.active).is_none_or(|t| t.file.is_none())
    }
    fn document(&self) -> Option<usize> {
        self.tabs.get(self.active).and_then(|t| t.file).filter(|f| *f != BROKEN)
    }
    fn pdf_document(&self) -> Option<usize> {
        self.document().filter(|f| *f != EPUB)
    }
    fn epub_tab(&self) -> Option<&TabM> {
        self.tabs.get(self.active).filter(|t| t.file == Some(EPUB))
    }
    fn names(&self) -> bool {
        self.start_view() && self.waiting.is_some()
    }
}

fn task_of(slug: usize) -> Option<&'static task::Task> {
    task::from_query(&format!("?view=desktop&tool={}", SLUGS[slug]))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    tabs: Vec<String>,
    active: usize,
    start: bool,
    /// The start screen's words for a waiting tool, and its Cancel.
    headline: Option<String>,
    cancel: bool,
    /// What the step left over the window before it was closed again.
    surface: Option<String>,
    error: Option<String>,
    /// Something still over the window after Esc.
    stuck: Option<String>,
    /// The toolbar's own tools: as listed, and as drawn.
    listed: Vec<String>,
    drawn: Vec<String>,
    /// Presented rects for every mounted live toolbar button, in toolbar order.
    drawn_rects: Vec<(String, [f32; 4])>,
    /// Presented rect and disabled state for `tool-back` and `tool-forward`, when mounted.
    nav_buttons: [Option<([f32; 4], bool)>; 2],
    nav_shift: Option<String>,
    can_back: bool,
    can_forward: bool,
    panel: Option<PanelSnap>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PanelSnap {
    /// Commands that can run and aren't in it, and rows that shouldn't be.
    missing: Vec<String>,
    extra: Vec<String>,
    /// Rows out of the window or under another.
    off: Vec<String>,
    groups: usize,
    viewport_w: f32,
    narrow: bool,
    popover_rect: Option<[f32; 4]>,
    group_rects: Vec<[f32; 4]>,
    a11y_issues: Vec<String>,
    /// All tools listed find-form-fields.
    find_form_fields: bool,
}

/// What's over the window: the last dialog's name, else the page tool armed.
fn surface(rt: &Rt) -> Option<String> {
    let dialog = rt.elements().into_iter().filter(|e| !e.exiting && (e.role == "dialog" || e.role == "alertdialog")).filter_map(|e| e.label.clone()).next_back();
    dialog.or(match rt.state.edit.mk.tool {
        Tool::Redact => Some("tool: redact".into()),
        Tool::Text => Some("tool: edit-text".into()),
        _ if rt.state.search_open => Some("find bar".into()),
        _ => None,
    })
}

fn escape(rt: &mut Rt) {
    key(rt, Key::Escape, Mods::default());
    settle(rt);
}

fn click(rt: &mut Rt, k: &str) -> Result<(), String> {
    rt.try_click(k).map_err(|e| format!("{k}: {e}"))?;
    settle(rt);
    Ok(())
}

fn open_panel(rt: &mut Rt) -> Result<(), String> {
    click(rt, "more")?;
    click(rt, "more-all-tools")
}

fn flat_form_pdf() -> Vec<u8> {
    let content = "0.05 0.05 0.05 RG 1 w 80 180 150 20 re S\n0.05 0.05 0.05 RG 1 w 80 120 150 20 re S\n0 0 0 rg BT /F1 10 Tf 30 186 Td (Surname:) Tj ET\nBT /F1 10 Tf 30 126 Td (Email:) Tj ET\n";
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 260] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ])
}

fn has_key(rt: &Rt, key: &str) -> bool {
    rt.elements().into_iter().any(|e| !e.exiting && e.opacity > 0.01 && e.key.as_deref() == Some(key))
}

fn key_words(rt: &Rt, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for e in rt.elements() {
        if e.exiting || e.opacity <= 0.01 || e.layer_opacity <= 0.01 {
            continue;
        }
        if e.key.as_deref() == Some(key) {
            for w in [e.label.clone(), e.accessible_name.clone(), e.text.clone()].into_iter().flatten() {
                if !w.is_empty() && !out.contains(&w) {
                    out.push(w);
                }
            }
        }
        if e.role == "text"
            && e.path.contains(key)
            && let Some(t) = &e.text
            && !t.is_empty()
            && !out.contains(t)
        {
            out.push(t.clone());
        }
    }
    out
}

fn pump(rt: &mut Rt) {
    rt.frame(super::FRAME);
    rt.settle_all();
}

fn wait_for(rt: &mut Rt, what: &str, done: impl Fn(&Rt) -> bool) -> Result<(), String> {
    let start = Instant::now();
    let mut n = 0u32;
    while !done(rt) {
        if let Some(e) = &rt.state.edit.error {
            return Err(format!("{what}: edit error {e}"));
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(format!("{what}: timed out"));
        }
        n += 1;
        if n % 16 == 0 {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            std::thread::yield_now();
        }
        pump(rt);
    }
    settle(rt);
    Ok(())
}

fn set_language(rt: &mut Rt, tag: &str) {
    reader_desktop::config::set("language", Some(tag));
    reader_desktop::i18n::reread();
    rt.invalidate();
    settle(rt);
}

fn trigger_find_fields(rt: &mut Rt) -> Result<(), String> {
    open_panel(rt)?;
    click(rt, "all-tools-find-form-fields")
}

/// Open `bytes` as a temp tab, run `f` on it, then remove it and put the original tab, sidebar
/// and panel back, so the test's model and snapshot stay untouched.
fn with_temp_pdf(rt: &mut Rt, dir: &Path, name: &str, bytes: Vec<u8>, f: impl FnOnce(&mut Rt) -> Result<(), String>) -> Result<(), String> {
    let path = dir.join(name);
    std::fs::write(&path, bytes).map_err(|e| format!("write {name}: {e}"))?;
    let before_ids: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
    let orig_active_id = rt.state.tabs.get(rt.state.active).map(|t| t.id);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_panel = rt.state.edit.panel;
    let prev_preferred = rt.state.edit.preferred_panel;
    let prev_popup = rt.state.popup.take();
    rt.state.open_path(path);
    settle(rt);
    let Some(temp) = rt.state.tabs.iter().find(|t| !before_ids.contains(&t.id)).map(|t| t.id) else {
        rt.state.popup = prev_popup;
        return Err(format!("{name}: no tab opened"));
    };
    let outcome = (|| -> Result<(), String> {
        if let Some(i) = rt.state.tabs.iter().position(|t| t.id == temp) {
            rt.state.active = i;
        }
        rt.invalidate();
        wait_for(rt, &format!("{name} layout"), |rt| rt.state.tab().is_some_and(|t| t.id == temp && t.doc.is_some() && t.view.layout.len() > 0))?;
        f(rt)
    })();
    reader_desktop::edit::find_fields::close(&mut rt.state);
    rt.state.edit.ff = Default::default();
    rt.state.edit.error = None;
    if rt.state.edit.fm.focus.is_some_and(|f| f.0 == temp) {
        rt.state.edit.fm.focus = None;
    }
    if let Some(i) = rt.state.tabs.iter().position(|t| t.id == temp) {
        rt.state.tabs.remove(i);
    }
    rt.state.edit.panel = prev_panel;
    rt.state.edit.preferred_panel = prev_preferred;
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    if let Some(id) = orig_active_id
        && let Some(i) = rt.state.tabs.iter().position(|t| t.id == id)
    {
        rt.state.active = i;
    } else {
        rt.state.active = rt.state.active.min(rt.state.tabs.len().saturating_sub(1));
    }
    settle(rt);
    outcome
}

fn check_note_fit(rt: &Rt, tag: &str) -> Result<String, String> {
    let elems = rt.elements();
    let note = elems
        .iter()
        .find(|e| !e.exiting && e.opacity > 0.01 && e.key.as_deref() == Some("fields-note"))
        .ok_or_else(|| format!("{tag}: fields-note is missing"))?;
    let note_rect = note.rect;
    if note_rect[0] < -0.5 || note_rect[1] < -0.5 || note_rect[0] + note_rect[2] > WINDOW.0 + 0.5 || note_rect[1] + note_rect[3] > WINDOW.1 + 0.5 || note_rect[2] > WINDOW.0 + 0.5 {
        return Err(format!("{tag}: fields-note {note_rect:?} leaves the window {WINDOW:?}"));
    }
    let text = elems
        .iter()
        .filter(|e| !e.exiting && e.opacity > 0.01 && e.role == "text" && e.path.contains("fields-note"))
        .find(|e| e.text.as_deref().is_some_and(|t| !t.trim().is_empty()))
        .ok_or_else(|| format!("{tag}: fields-note has no text"))?;
    let text_rect = text.rect;
    let laid = text.text_size.map_or(text_rect[2], |s| s[0].max(text_rect[2]));
    if text.text_cut {
        return Err(format!("{tag}: fields-note text was cut"));
    }
    if note_rect[2] + 0.5 < laid {
        return Err(format!("{tag}: fields-note width {:.1} doesn't fit its text {:.1}", note_rect[2], laid));
    }
    if text_rect[0] < note_rect[0] - 0.5 || text_rect[0] + text_rect[2] > note_rect[0] + note_rect[2] + 0.5 {
        return Err(format!("{tag}: fields-note text {text_rect:?} escapes note {note_rect:?}"));
    }
    Ok(text.text.clone().unwrap_or_default())
}

fn run_find_fields(rt: &mut Rt, dir: &Path, kind: u8) -> Result<(), String> {
    set_language(rt, "en");
    match kind {
        0 => with_temp_pdf(rt, dir, "tools-find-toggled.pdf", flat_form_pdf(), |rt| {
            trigger_find_fields(rt)?;
            wait_for(rt, "find fields review", |rt| has_key(rt, "fields-pill") && has_key(rt, "fields-add") && has_key(rt, "blank-0") && has_key(rt, "blank-1"))?;
            let before = key_words(rt, "fields-add").join(" ");
            click(rt, "blank-0")?;
            if has_key(rt, "fields-add") {
                let after = key_words(rt, "fields-add").join(" ");
                if !before.is_empty() && !after.is_empty() && before == after {
                    return Err(format!("toggling blank-0 off didn't update fields-add ({before:?} -> {after:?})"));
                }
            }
            click(rt, "fields-add")?;
            wait_for(rt, "one field added", |rt| rt.state.tab().is_some_and(|t| t.edit.fields.len() == 1))?;
            Ok(())
        }),
        1 => with_temp_pdf(rt, dir, "tools-find-undo.pdf", flat_form_pdf(), |rt| {
            trigger_find_fields(rt)?;
            wait_for(rt, "find fields review for undo", |rt| has_key(rt, "fields-pill") && has_key(rt, "fields-add") && has_key(rt, "blank-0") && has_key(rt, "blank-1"))?;
            click(rt, "fields-add")?;
            wait_for(rt, "two fields added", |rt| rt.state.tab().is_some_and(|t| t.edit.fields.len() == 2))?;
            wait_for(rt, "first added field focused", |rt| rt.elements().into_iter().any(|e| !e.exiting && e.focused && e.key.as_deref().is_some_and(|k| k.starts_with("form-"))))?;
            if !rt.state.edit.fm.text.text.is_empty() {
                return Err("typing present before single-step undo".into());
            }
            key(rt, Key::Text("z".into()), super::primary_mod());
            settle(rt);
            let left = rt.state.tab().map_or(usize::MAX, |t| t.edit.fields.len());
            if left != 0 {
                return Err(format!("single-step undo left {left} of 2 added fields"));
            }
            Ok(())
        }),
        2 => with_temp_pdf(rt, dir, "tools-find-empty.pdf", common::pages_by_width(&[400]), |rt| {
            trigger_find_fields(rt)?;
            wait_for(rt, "no blanks note", |rt| has_key(rt, "fields-note"))?;
            let mut en_text: Option<String> = None;
            let mut outcome = Ok(());
            for tag in ["en", "es", "de", "pt-BR", "id"] {
                set_language(rt, tag);
                if !has_key(rt, "fields-note") {
                    outcome = Err(format!("{tag}: fields-note disappeared"));
                    break;
                }
                match check_note_fit(rt, tag) {
                    Ok(text) => {
                        if tag == "en" {
                            en_text = Some(text);
                        } else if en_text.as_deref() == Some(text.as_str()) {
                            outcome = Err(format!("{tag}: fields-note stayed in English"));
                            break;
                        }
                    }
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            set_language(rt, "en");
            outcome
        }),
        _ => Err(format!("unknown find-fields check {kind}")),
    }?;
    rt.state.edit.error = None;
    Ok(())
}

fn panel_snap(rt: &mut Rt, narrow: bool, baseline_a11y: &[String]) -> PanelSnap {
    let want: Vec<String> = toolbox::GROUPS.iter().flat_map(|g| g.tools).filter(|id| commands::by_id(id).is_some_and(|c| c.is_enabled(&rt.state))).map(|id| id.to_string()).collect();
    let rows: Vec<(String, [f32; 4])> = rt.elements().iter().filter(|e| !e.exiting).filter_map(|e| Some((e.key.as_deref()?.strip_prefix("all-tools-").filter(|id| commands::by_id(id).is_some())?.to_string(), e.rect))).collect();
    let (w, _) = rt.viewport();
    let mut off = Vec::new();
    for (i, (id, r)) in rows.iter().enumerate() {
        // A low window scrolls the panel; it never reaches past the sides.
        if r[0] < -0.5 || r[0] + r[2] > w + 0.5 || r[2] < 120.0 {
            off.push(format!("{id} at {r:?} in a window {w} wide"));
        }
        for (other, o) in &rows[..i] {
            if (r[0] + r[2]).min(o[0] + o[2]) - r[0].max(o[0]) > 0.5 && (r[1] + r[3]).min(o[1] + o[3]) - r[1].max(o[1]) > 0.5 {
                off.push(format!("{id} over {other}"));
            }
        }
    }
    let has = |id: &str| rows.iter().any(|(r, _)| r == id);
    let group_rects: Vec<[f32; 4]> = toolbox::GROUPS.iter().filter_map(|g| rt.presented(g.id).map(|(r, _)| r)).collect();
    let a11y_issues: Vec<String> = rt
        .a11y_audit()
        .into_iter()
        .filter_map(|i| {
            let panel_owned = i.key.as_deref().is_some_and(|k| k.starts_with("all-tools") || k.starts_with("tools-"));
            let text = format!("{i:?}");
            (panel_owned || !baseline_a11y.contains(&text)).then_some(text)
        })
        .collect();
    PanelSnap {
        missing: want.iter().filter(|id| !has(id)).cloned().collect(),
        extra: rows.iter().map(|(id, _)| id).filter(|id| !want.contains(id)).cloned().collect(),
        off,
        groups: group_rects.len(),
        viewport_w: w,
        narrow,
        popover_rect: rt.presented("all-tools-content").map(|(r, _)| r),
        group_rects,
        a11y_issues,
        find_form_fields: has("find-form-fields"),
    }
}

fn apply(rt: &mut Rt, action: &Action, bug: Option<&str>, dir: &Path) -> Result<Snap, String> {
    let mut panel = None;
    match action {
        Action::Visit(slug) => {
            // As a launch reads its address (`task::launch`): one it doesn't know changes nothing.
            if let Some(t) = task_of(*slug) {
                task::arm(&mut rt.state, t);
            }
        }
        Action::Open(i) => rt.state.open_path(dir.join(FILES[*i])),
        Action::Cancel { esc } => {
            let waiting = rt.state.start.task;
            if *esc { escape(rt) } else { click(rt, "task-cancel")? }
            if bug == Some(BUG) {
                rt.state.start.task = waiting;
            }
        }
        Action::NewTab => rt.state.new_start_tab(None),
        Action::Close => {
            let i = rt.state.active;
            rt.state.close_tab(i);
        }
        Action::DropToMerge => {
            if !task::dropped(&mut rt.state, &[dir.join(FILES[FORM]), dir.join(FILES[PLAIN])]) {
                return Err("Merge didn't take the PDFs dropped on it".into());
            }
        }
        Action::Panel { narrow } => {
            if *narrow {
                rt.set_viewport((560.0, 480.0), 1.0);
                settle(rt);
            }
            let baseline_a11y: Vec<String> = rt.a11y_audit().into_iter().map(|i| format!("{i:?}")).collect();
            open_panel(rt)?;
            panel = Some(panel_snap(rt, *narrow, &baseline_a11y));
            escape(rt);
            if rt.presented("all-tools-scroll").is_some() && rt.state.custom.menu.is_some() {
                return Err("Esc didn't close All tools".into());
            }
            rt.set_viewport(WINDOW, 1.0);
        }
        Action::Press(i) => {
            open_panel(rt)?;
            click(rt, &format!("all-tools-{}", SHOWS[*i].0))?;
            if rt.state.custom.menu.is_some() {
                return Err(format!("All tools stayed open over {}", SHOWS[*i].0));
            }
        }
        Action::Pin(i) => {
            rt.update(|s, _| tools::customize(s));
            settle(rt);
            click(rt, &format!("grid-{}", PINS[*i]))?;
            click(rt, "tools-done")?;
        }
        Action::Reset => {
            rt.update(|s, _| tools::customize(s));
            settle(rt);
            click(rt, "tools-reset")?;
            click(rt, "tools-done")?;
        }
        Action::JumpEpub => {
            rt.update(|s, _| {
                let target = if s.tab().is_some_and(|t| t.view.current_page(s.viewport) == 0) { 2 } else { 0 };
                nav::jump(s, move |s| s.go_to_page(target, None));
            });
        }
        Action::NavToolbar { forward } => {
            click(rt, if *forward { "tool-forward" } else { "tool-back" })?;
        }
        Action::FindFields { kind } => {
            run_find_fields(rt, dir, *kind)?;
        }
    }
    settle(rt);
    let mut snap = if bug == Some(BUG_READONLY_NAV_DROP)
        && rt.state.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| !d.is_editable())
    {
        // Planted pre-fix regression: filter read-only toolbar tools by `is_enabled` instead of
        // document applicability so temporarily disabled nav buttons vanish and shift layout.
        let saved = rt.state.tool_ids.clone();
        let filtered: Vec<String> = saved
            .clone()
            .unwrap_or_else(|| tools::DEFAULT.iter().map(|id| (*id).to_string()).collect())
            .into_iter()
            .filter(|id| commands::tool(id).is_some_and(|c| c.is_enabled(&rt.state)))
            .collect();
        rt.state.tool_ids = Some(filtered);
        settle(rt);
        let mut s_snap = snap(rt, bug);
        // Restore the user's saved tool list so `listed` stays unchanged while `drawn` and
        // `nav_buttons` capture the broken live toolbar render.
        rt.state.tool_ids = saved;
        settle(rt);
        s_snap.listed = rt.state.tool_ids.clone().unwrap_or_else(|| tools::DEFAULT.iter().map(|t| t.to_string()).collect());
        s_snap
    } else {
        snap(rt, bug)
    };
    if rt.state.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| !d.is_editable()) {
        NAV_BASELINE.with(|cell| {
            let mut base = cell.borrow_mut();
            match base.as_ref() {
                Some((listed, prev)) if *listed == snap.listed => {
                    if prev.len() != snap.drawn_rects.len() {
                        snap.nav_shift = Some(format!("EPUB toolbar button set changed without tool list change: {:?} -> {:?}", prev, snap.drawn_rects));
                    } else {
                        for ((want_id, want), (got_id, got)) in prev.iter().zip(&snap.drawn_rects) {
                            if want_id != got_id || (0..4).any(|i| (got[i] - want[i]).abs() > 0.05) {
                                snap.nav_shift = Some(format!("{want_id} shifted on EPUB: {want:?} -> {got_id} {got:?}"));
                                break;
                            }
                        }
                    }
                }
                _ => *base = Some((snap.listed.clone(), snap.drawn_rects.clone())),
            }
        });
    }
    snap.panel = panel;
    // What the step opened goes again, so the next one starts from the window.
    for _ in 0..3 {
        if surface(rt).is_none() {
            break;
        }
        escape(rt);
    }
    rt.state.edit.error = None;
    settle(rt);
    snap.stuck = surface(rt);
    Ok(snap)
}

fn snap(rt: &Rt, bug: Option<&str>) -> Snap {
    let s = &rt.state;
    let mut listed: Vec<String> = s.tool_ids.clone().unwrap_or_else(|| tools::DEFAULT.iter().map(|t| t.to_string()).collect());
    if bug == Some(BUG_BLOAT) && s.tab().is_some_and(|t| t.doc.is_some()) {
        listed.push(toolbox::ID.into());
    }
    let elems = rt.elements();
    let words = |k: &str| elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some(k)).map(|e| e.label.clone().or(e.text.clone()).unwrap_or_default());
    let nav_info = |k: &str| elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some(k)).map(|e| (e.rect, e.disabled));
    let known: Vec<&str> = tools::all_tools().filter_map(|c| c.tool.map(|(id, _)| id)).collect();
    Snap {
        tabs: s.tabs.iter().map(|t| if t.start { "start".into() } else { t.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }).collect(),
        active: s.active,
        start: s.tabs.is_empty() || s.start_active(),
        headline: words("start-headline"),
        cancel: rt.presented("task-cancel").is_some(),
        surface: surface(rt),
        error: s.edit.error.clone(),
        stuck: None,
        drawn: elems.iter().filter(|e| !e.exiting).filter_map(|e| e.key.as_deref()?.strip_prefix("tool-").filter(|id| known.contains(id)).map(String::from)).collect(),
        drawn_rects: elems.iter().filter(|e| !e.exiting).filter_map(|e| Some((e.key.as_deref()?.strip_prefix("tool-").filter(|id| known.contains(id))?.to_string(), e.rect))).collect(),
        listed,
        nav_buttons: [nav_info("tool-back"), nav_info("tool-forward")],
        nav_shift: None,
        can_back: nav::can_back(s),
        can_forward: nav::can_forward(s),
        panel: None,
    }
}

/// The settings are the process's: the toolbar goes back to its own before and after a trial.
pub(super) struct ToolsApp(Option<Desktop>);

impl Drop for ToolsApp {
    fn drop(&mut self) {
        drop(self.0.take());
        reader_desktop::config::set("toolbar.tools", None::<bool>);
    }
}

pub(super) struct ToolsHost;

impl ToolsHost {
    fn run(app: &ToolsApp, f: impl FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static) -> Result<Snap, Failure> {
        let (tx, rx) = channel();
        let desktop = app.0.as_ref().ok_or_else(|| Failure::assert(HOST, "no app"))?;
        desktop
            .run(move |rt| {
                let _ = tx.send(f(rt)?);
                Ok(super::Snap::default())
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        rx.recv().map_err(|_| Failure::assert(HOST, "no snapshot"))
    }
}

impl Host for ToolsHost {
    type App = ToolsApp;
    type Action = Action;
    type Reply = ();
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<ToolsApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let form = common::pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /DA (/Helv 12 Tf 0 g) >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 600] /Annots [5 0 R 6 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 600] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ada) /Rect [40 500 240 530] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>".into(),
            "<< /Type /Annot /Subtype /Square /Rect [40 300 140 360] /C [1 0 0] /P 3 0 R /F 4 >>".into(),
        ]);
        let epub = three_chapter_epub().map_err(|e| Failure::assert(HOST, e))?;
        for (name, bytes) in FILES.iter().zip([form, common::pages_by_width(&[400]), b"just notes, not a PDF".to_vec(), epub]) {
            std::fs::write(dir.join(name), bytes).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        }
        reader_desktop::config::set("toolbar.tools", None::<bool>);
        let view_bug = ctx.bug.as_deref().filter(|b| *b == BUG_EMPTY_COLUMNS).map(str::to_string);
        let app = ToolsApp(Some(Desktop::start_with_bug(dir, view_bug)?));
        Self::run(&app, |rt| {
            rt.state.tabs.clear();
            rt.state.tool_ids = None;
            NAV_BASELINE.with(|b| *b.borrow_mut() = None);
            settle(rt);
            Ok(Snap::default())
        })?;
        Ok(app)
    }

    fn act(&self, app: &mut ToolsApp, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let dir = app.0.as_ref().map(|d| d.dir.clone()).unwrap_or_default();
        Self::run(app, move |rt| {
            let snap = apply(rt, &action, bug.as_deref(), &dir)?;
            LAST.with(|l| *l.borrow_mut() = Some(snap.clone()));
            Ok(snap)
        })
        .map(drop)
    }

    fn observe(&self, app: &ToolsApp, _ctx: &HostCtx) -> Option<Snap> {
        // As the last step left it: what it opened is closed by now.
        Self::run(app, |_| Ok(LAST.with(|l| l.borrow().clone()).unwrap_or_default())).ok()
    }
}

thread_local! {
    /// The last step's snapshot, on the app's own thread.
    static LAST: std::cell::RefCell<Option<Snap>> = const { std::cell::RefCell::new(None) };
    /// Baseline rects of every mounted EPUB toolbar button for the current tool list.
    static NAV_BASELINE: std::cell::RefCell<Option<(Vec<String>, Vec<(String, [f32; 4])>)>> = const { std::cell::RefCell::new(None) };
}

pub(super) struct ToolsSurface;

/// The tool `slug` on `file`, open now: what it shows.
fn runs(slug: usize, file: usize) -> Option<Shown> {
    let task = task_of(slug)?;
    if (file == PLAIN || file == EPUB) && matches!(task.command, "split" | "flatten-forms-and-markup") {
        return Some(Shown::CantUse);
    }
    if file == EPUB && !matches!(task.command, "find" | "export-word" | "export-excel") {
        return None;
    }
    Some(Shown::Surface(task.command.into()))
}

/// Opens `file` in the model, `slug` waiting for it.
fn open(m: &mut Model, file: usize) {
    let slug = if m.start_view() {
        m.waiting.take().filter(|s| task_of(*s).is_some_and(|t| t.on_document))
    } else {
        m.tabs[m.active].left.take()
    };
    let start = m.tabs.get(m.active).is_some_and(|t| t.file.is_none());
    if let Some(j) = m.tabs.iter().position(|t| t.file == Some(file)) {
        let from = m.active;
        m.active = j;
        if start {
            m.tabs.remove(from);
            m.active -= usize::from(from < j);
        }
    } else if start {
        m.tabs[m.active] = TabM { file: Some(file), left: None, nav_back: 0, nav_forward: 0 };
    } else {
        m.tabs.push(TabM { file: Some(file), left: None, nav_back: 0, nav_forward: 0 });
        m.active = m.tabs.len() - 1;
    }
    match slug {
        Some(s) if file == BROKEN => m.tabs[m.active].left = Some(s),
        Some(s) => m.shown = runs(s, file),
        // Re-opening an already-open tab replaces its pending task with None (App::open_path).
        None => m.tabs[m.active].left = None,
    }
}

impl Test for ToolsSurface {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Every tool is listed under All tools and runs from it; a tool asked for by address waits on the start screen, runs once on the PDF opened there, and not when cancelled; the toolbar keeps to its default tools and the ones pinned".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ToolsHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut out: Vec<Choice<Action>> = (0..SLUGS.len()).map(|i| Choice::exact(Action::Visit(i))).collect();
        for i in 0..FILES.len() {
            out.push(Choice::exact(Action::Open(i)).weight(4));
        }
        out.push(Choice::exact(Action::NewTab).weight(2));
        if !m.tabs.is_empty() {
            out.push(Choice::exact(Action::Close).weight(4));
        }
        if m.names() {
            for esc in [false, true] {
                out.push(Choice::exact(Action::Cancel { esc }).weight(4));
            }
            if m.waiting.is_some_and(|s| SLUGS[s] == "merge") {
                out.push(Choice::exact(Action::DropToMerge).weight(6));
            }
        }
        if m.document().is_some() {
            let wide_w = if m.epub_tab().is_some() { 5 } else { 2 };
            out.push(Choice::exact(Action::Panel { narrow: false }).weight(wide_w));
            out.push(Choice::exact(Action::Panel { narrow: true }).weight(2));
            for kind in 0..3 {
                out.push(Choice::exact(Action::FindFields { kind }).weight(5));
            }
        }
        if let Some(file) = m.pdf_document() {
            for (i, (id, _)) in SHOWS.iter().enumerate() {
                // Not one that can't run on it: that isn't in the panel. Sign and Edit text are the
                // toolbar's, and Properties' titles are checked on the form.
                let listed = toolbox::GROUPS.iter().any(|g| g.tools.contains(id));
                if listed && (file == FORM || !matches!(*id, "split" | "flatten-forms-and-markup" | "remove-metadata" | "show-fonts" | "show-security")) {
                    out.push(Choice::exact(Action::Press(i)));
                }
            }
        }
        if m.document().is_some() {
            for i in (0..PINS.len()).filter(|i| !m.pins.contains(i)) {
                let w = if m.epub_tab().is_some() && matches!(i, PIN_BACK | PIN_FORWARD) { 5 } else { 2 };
                out.push(Choice::exact(Action::Pin(i)).weight(w));
            }
            if !m.pins.is_empty() {
                out.push(Choice::exact(Action::Reset).weight(2));
            }
        }
        if let Some(tab) = m.epub_tab() {
            out.push(Choice::exact(Action::JumpEpub).weight(4));
            if tab.nav_back > 0 && m.pins.contains(&PIN_BACK) {
                out.push(Choice::exact(Action::NavToolbar { forward: false }).weight(5));
            }
            if tab.nav_forward > 0 && m.pins.contains(&PIN_FORWARD) {
                out.push(Choice::exact(Action::NavToolbar { forward: true }).weight(5));
            }
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        (m.shown, m.panel) = (None, false);
        match &action {
            Action::Visit(slug) => {
                if task_of(*slug).is_some() {
                    if !m.start_view() {
                        new_tab(m);
                    }
                    m.waiting = Some(*slug);
                }
            }
            Action::Open(i) => open(m, *i),
            Action::Cancel { .. } => m.waiting = None,
            Action::NewTab => new_tab(m),
            Action::Close => {
                let tab = m.tabs.remove(m.active);
                m.active = m.active.min(m.tabs.len().saturating_sub(1));
                if tab.file.is_none() {
                    m.waiting = None;
                } else if m.tabs.is_empty() {
                    m.waiting = tab.left;
                }
            }
            Action::DropToMerge => m.shown = Some(Shown::Surface("merge-pdfs".into())),
            Action::Panel { .. } => m.panel = true,
            Action::Press(i) => m.shown = Some(Shown::Surface(SHOWS[*i].0.into())),
            Action::Pin(i) => m.pins.push(*i),
            Action::Reset => m.pins.clear(),
            Action::JumpEpub => {
                if let Some(tab) = m.tabs.get_mut(m.active) {
                    tab.nav_back += 1;
                    tab.nav_forward = 0;
                }
            }
            Action::NavToolbar { forward } => {
                if let Some(tab) = m.tabs.get_mut(m.active) {
                    if *forward {
                        tab.nav_forward = tab.nav_forward.saturating_sub(1);
                        tab.nav_back += 1;
                    } else {
                        tab.nav_back = tab.nav_back.saturating_sub(1);
                        tab.nav_forward += 1;
                    }
                }
            }
            // The action opens a temp form in a temp tab and restores the window, so the model
            // keeps its tabs and nothing changed.
            Action::FindFields { .. } => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let Some(snap) = w.snapshot(HOST).filter(|v| !v.is_null()) else { return Ok(()) };
        let snap: Snap = serde_json::from_value(Value::clone(snap)).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        if snap.listed.is_empty() {
            return Ok(());
        }
        let m = &*w.state;
        let fail = |name: &str, what: String| Err(Failure::assert(name, format!("{what}; app: {snap:?}")));
        let tabs: Vec<String> = m.tabs.iter().map(|t| t.file.map_or("start", |f| FILES[f]).to_string()).collect();
        if snap.tabs != tabs || (!tabs.is_empty() && snap.active != m.active) {
            return fail("tabs", format!("the tabs should be {tabs:?} with {} in view", m.active));
        }
        if snap.start != m.start_view() || snap.cancel != m.names() {
            return fail("start", format!("the start screen in view should be {} and naming a job {}", m.start_view(), m.names()));
        }
        // The headline's own words, from the task that waits (the plain start screen says Open a PDF
        // or shows the recent files).
        if let Some(t) = m.waiting.filter(|_| m.start_view()).and_then(task_of)
            && snap.headline.as_deref() != Some((t.headline)())
        {
            return fail("headline", format!("the start screen should say {:?}", (t.headline)()));
        }
        match &m.shown {
            None if snap.surface.is_some() => return fail("uninvited", "nothing should have opened over the window".into()),
            None if snap.error.is_some() => return fail("uninvited", "nothing should have failed".into()),
            None => {}
            Some(Shown::CantUse) => {
                if snap.surface.is_some() || snap.error.is_none() {
                    return fail("cant-use", "a tool with nothing to do here should say so and open nothing".into());
                }
            }
            Some(Shown::Surface(id)) => {
                let words = SHOWS.iter().find(|(c, _)| c == id).map_or("Merge", |(_, w)| w);
                if !snap.surface.as_ref().is_some_and(|s| s.contains(words)) {
                    return fail("runs", format!("{id} should have opened ({words:?})"));
                }
            }
        }
        if snap.stuck.is_some() {
            return fail("stuck", "Esc should close what a tool opened".into());
        }
        let own: Vec<&str> = tools::DEFAULT.iter().copied().chain(m.pins.iter().map(|i| PINS[*i])).collect();
        if snap.listed != own || snap.drawn.iter().any(|id| !own.contains(&id.as_str())) {
            return fail("toolbar", format!("the toolbar's tools should be {own:?}"));
        }
        if let Some(tab) = m.epub_tab() {
            if pin_applies_to_epub("find-form-fields")
                || snap.listed.iter().any(|id| id == "find-form-fields")
                || snap.drawn.iter().any(|id| id == "find-form-fields")
                || snap.panel.as_ref().is_some_and(|p| p.find_form_fields)
            {
                return fail("readonly-find-fields", "find-form-fields is an edit tool and must stay hidden on a read-only EPUB".into());
            }
            let want_drawn: Vec<&str> = m.pins.iter().map(|&i| PINS[i]).filter(|id| pin_applies_to_epub(id)).collect();
            if snap.drawn != want_drawn {
                return fail("readonly-toolbar", format!("EPUB live toolbar should draw {want_drawn:?}, got {:?}", snap.drawn));
            }
            if snap.can_back != (tab.nav_back > 0) || snap.can_forward != (tab.nav_forward > 0) {
                return fail("readonly-nav-history", format!("EPUB nav history expected ({}, {}), got ({}, {})", tab.nav_back > 0, tab.nav_forward > 0, snap.can_back, snap.can_forward));
            }
            let nav_specs = [(PIN_BACK, "back", snap.can_back), (PIN_FORWARD, "forward", snap.can_forward)];
            for (slot, (pin_idx, name, can_go)) in nav_specs.into_iter().enumerate() {
                if m.pins.contains(&pin_idx) {
                    let Some((_, disabled)) = snap.nav_buttons[slot] else {
                        return fail("readonly-nav-missing", format!("pinned {name} button vanished on EPUB"));
                    };
                    if disabled != !can_go {
                        return fail("readonly-nav-disabled", format!("pinned {name} disabled={disabled}, expected {}", !can_go));
                    }
                } else if snap.nav_buttons[slot].is_some() {
                    return fail("readonly-nav-extra", format!("unpinned {name} button appeared on EPUB"));
                }
            }
            if let Some(shift) = &snap.nav_shift {
                return fail("readonly-nav-shift", shift.clone());
            }
        }
        if let Some(p) = &snap.panel {
            if m.epub_tab().is_none() && !p.find_form_fields {
                return fail("panel-find-fields", "All tools on a PDF should list find-form-fields".into());
            }
            let want_groups = if m.epub_tab().is_some() { 2 } else { toolbox::GROUPS.len() };
            if !p.missing.is_empty() || !p.extra.is_empty() || !p.off.is_empty() || p.groups != want_groups {
                return fail("panel", format!("All tools should list every tool that can run now ({want_groups} groups), each in its place"));
            }
            if !p.a11y_issues.is_empty() {
                return fail("panel-a11y", format!("All tools open had a11y_audit defects: {:?}", p.a11y_issues));
            }
            let Some(pop) = p.popover_rect else {
                return fail("panel-popover", "missing all-tools-content popover rect".into());
            };
            if pop[2] <= 0.0 || pop[0] < -0.5 || pop[0] + pop[2] > p.viewport_w + 0.5 {
                return fail("panel-bounds", format!("All tools popover {pop:?} escapes viewport width {}", p.viewport_w));
            }
            let u_left = p.group_rects.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
            let u_right = p.group_rects.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
            let left_margin = u_left - pop[0];
            let right_margin = (pop[0] + pop[2]) - u_right;
            let fill_ratio = (u_right - u_left) / pop[2];
            if left_margin < -0.5 || left_margin > 24.0 || right_margin < -0.5 || right_margin > 24.0 || fill_ratio < 0.85 {
                return fail(
                    "panel-empty-columns",
                    format!(
                        "All tools popover has trailing blank column space: pop={pop:?}, groups={:?}, margins=({left_margin:.1}, {right_margin:.1}), fill={fill_ratio:.2}",
                        p.group_rects
                    ),
                );
            }
            let mut xs: Vec<f32> = Vec::new();
            for r in &p.group_rects {
                if !xs.iter().any(|x| (*x - r[0]).abs() <= 1.0) {
                    xs.push(r[0]);
                }
            }
            if !p.narrow {
                if xs.len() != want_groups {
                    return fail("panel-columns", format!("wide All tools expected {want_groups} columns, got {} ({:?})", xs.len(), p.group_rects));
                }
                if m.epub_tab().is_some() && pop[2] > 550.0 {
                    return fail("panel-epub-width", format!("wide EPUB All tools popover too wide ({:.1} pt, expected compact 2-column width <= 550 pt)", pop[2]));
                }
            }
        }
        if m.panel != snap.panel.is_some() {
            return fail("panel", "All tools should have opened".into());
        }
        Ok(())
    }
}

/// ⌘T, or an address followed over a document: the one Start tab, in front.
fn new_tab(m: &mut Model) {
    match m.tabs.iter().position(|t| t.file.is_none()) {
        Some(i) => m.active = i,
        None => {
            m.tabs.push(TabM { file: None, left: None, nav_back: 0, nav_forward: 0 });
            m.active = m.tabs.len() - 1;
            m.waiting = None;
        }
    }
}

fn three_chapter_epub() -> Result<Vec<u8>, String> {
    let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="pub-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="pub-id">urn:uuid:12171217-1217-4217-8217-121712171217</dc:identifier>
    <dc:title>Tools Surface EPUB</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch3" href="ch3.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
    <itemref idref="ch3"/>
  </spine>
</package>"#;
    let chapter = |n: usize| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter {n}</title></head>
<body><h1>Chapter {n}</h1><p>Body text for chapter {n}.</p></body></html>"#
        )
    };
    let entries = vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec()),
        ("META-INF/container.xml".to_string(), container.as_bytes().to_vec()),
        ("OEBPS/content.opf".to_string(), opf.as_bytes().to_vec()),
        ("OEBPS/ch1.xhtml".to_string(), chapter(1).into_bytes()),
        ("OEBPS/ch2.xhtml".to_string(), chapter(2).into_bytes()),
        ("OEBPS/ch3.xhtml".to_string(), chapter(3).into_bytes()),
    ];
    reader_export::images::bundle_zip(&entries).map_err(|e| format!("bundle epub: {e}"))
}
