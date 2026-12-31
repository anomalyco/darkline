//! Renaming an open file in place, driven as a person does: clicking the active tab's title or
//! File ▸ Rename…, typing a name over the preselected stem, cancelling, submitting invalid or
//! colliding names, renaming with and without the extension, a case-only rename, and dragging a
//! tab title to reorder without opening Rename. Two real 2-page PDFs are open beside a third file
//! on disk with distinct bytes; view changes and page rotation make a tab dirty before renaming.
//! After every step: the exact files and their bytes on disk, tab order, titles and paths, the
//! page, zoom and scroll each tab shows, its dirty state, the recent files, the Rename dialog's
//! field and error, and a clean a11y audit while the dialog is open.
//!
//! --plant-bug overwrites the colliding file with the renamed one (a rename that loses the
//! existing file): the disk invariant fails at once. The other planted faults, by --bug-name:
//! `desktop-ui-rename-tab-inactive-opens` (clicking an inactive tab opens Rename for it) and
//! `desktop-ui-rename-tab-drops-dirty` (a valid rename saves the tab's unsaved edits to the new
//! file).

use super::{Desktop, FRAME, Pdf, Rt, key, mod_key, page, page_text, settle, stream};
use crate::common;
use reader_desktop::rune::{Key, Mods};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const HOST: &str = "desktop-ui-rename-tab";
const BUG_OVERWRITE: &str = "desktop-ui-rename-tab-overwrite";
const BUG_INACTIVE_OPENS: &str = "desktop-ui-rename-tab-inactive-opens";
const BUG_DROPS_DIRTY: &str = "desktop-ui-rename-tab-drops-dirty";
const CANCEL_NAME: &str = "cancel-me";
const ALPHA: &str = "alpha.pdf";
const BETA: &str = "beta.2026.pdf";
const TAKEN: &str = "taken.pdf";

/// A real two-page PDF with distinct text, so each fixture has distinct bytes.
fn fixture_pdf(label: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(3, page(600.0, 800.0, 5, 6, &[]));
    p.str(4, page(600.0, 800.0, 5, 7, &[]));
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(6, stream(&page_text(&format!("{label} first page")), ""));
    p.str(7, stream(&page_text(&format!("{label} second page")), ""));
    p.finish()
}

fn fixtures() -> [(&'static str, Vec<u8>); 3] {
    [(ALPHA, fixture_pdf("Alpha")), (BETA, fixture_pdf("Beta")), (TAKEN, fixture_pdf("Taken"))]
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn file_hash(path: &Path) -> u64 {
    hash_bytes(&std::fs::read(path).unwrap_or_default())
}

fn files_in(dir: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|n| n.to_str())
            {
                out.insert(name.to_string(), file_hash(&p));
            }
        }
    }
    out
}

fn file_name_str(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn invalid_raw(kind: u8) -> Option<&'static str> {
    match kind {
        0 => Some(""),
        1 => Some("bad/name"),
        2 => Some(".."),
        3 => Some("CON"),
        _ => None,
    }
}

fn valid_raw(n: u16, omit_ext: bool) -> String {
    if omit_ext { format!("doc-{n}") } else { format!("doc.{n}.pdf") }
}

fn valid_resolved(n: u16, omit_ext: bool) -> String {
    if omit_ext { format!("doc-{n}.pdf") } else { format!("doc.{n}.pdf") }
}

fn flip_first_case(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return s.to_string() };
    let flipped = if first.is_ascii_lowercase() {
        first.to_ascii_uppercase()
    } else if first.is_ascii_uppercase() {
        first.to_ascii_lowercase()
    } else {
        first
    };
    let mut out = String::with_capacity(s.len());
    out.push(flipped);
    out.push_str(chars.as_str());
    out
}

fn rename_recent(recent: &mut Vec<String>, old: &str, new: &str) {
    if old == new {
        return;
    }
    if let Some(pos) = recent.iter().position(|p| p == old) {
        recent[pos] = new.to_string();
        let mut seen = false;
        recent.retain(|p| {
            if p == new {
                if seen {
                    return false;
                }
                seen = true;
            }
            true
        });
    }
}

fn shown(rt: &Rt, key: &str) -> bool {
    rt.elements().into_iter().any(|e| {
        !e.exiting
            && e.opacity > 0.01
            && e.key.as_deref() == Some(key)
            && e.rect[2] > 1.0
            && e.rect[3] > 1.0
            && e.rect.iter().all(|v| v.is_finite())
    })
}

fn focused_within(rt: &Rt, key: &str) -> bool {
    let elems = rt.elements();
    let mut cur = elems.iter().position(|e| e.focused && !e.exiting);
    while let Some(i) = cur {
        if elems[i].key.as_deref() == Some(key) {
            return true;
        }
        cur = elems[i].parent;
    }
    false
}

fn type_name(rt: &mut Rt, text: &str) -> Result<(), String> {
    if !focused_within(rt, "rename-file-input") {
        return Err(format!("rename dialog input is not focused (focus {:?})", rt.core().focused_key().map(|k| k.to_string())));
    }
    mod_key(rt, 'a');
    if text.is_empty() {
        key(rt, Key::Backspace, Mods::default());
    } else {
        for ch in text.chars() {
            key(rt, Key::Text(ch.to_string()), Mods::default());
        }
    }
    settle(rt);
    let st = rt.state.rename.as_ref().ok_or("the Rename dialog closed while typing")?;
    if st.name.text != text {
        return Err(format!("the rename field holds {:?}, typed {text:?}", st.name.text));
    }
    Ok(())
}

fn submit(rt: &mut Rt, via_button: bool) -> Result<(), String> {
    if via_button {
        rt.try_click("rename-file-apply").map_err(|e| format!("rename Apply: {e}"))?;
    } else {
        if !focused_within(rt, "rename-file-input") {
            return Err("the rename input lost focus before Return".into());
        }
        key(rt, Key::Enter, Mods::default());
    }
    settle(rt);
    Ok(())
}

fn check_open(rt: &Rt) -> Result<(), String> {
    let tab = rt.state.tab().ok_or("no active tab")?;
    let st = rt.state.rename.as_deref().ok_or("Rename dialog did not open")?;
    if st.tab_id != tab.id {
        return Err(format!("Rename opened for tab {}, active is {}", st.tab_id, tab.id));
    }
    let orig = tab.path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("active tab has no file name")?;
    let (stem, ext) = reader_desktop::rename::split_stem_ext(&orig);
    if st.orig_name != orig || st.orig_ext != ext {
        return Err(format!("Rename holds {}{:?}, expected {orig}{ext:?}", st.orig_name, st.orig_ext));
    }
    if st.name.text != orig {
        return Err(format!("Rename field holds {:?}, expected {orig:?}", st.name.text));
    }
    if st.name.selected() != stem || st.name.range() != (0, stem.len()) {
        return Err(format!("stem {stem:?} not preselected: selected {:?}, range {:?}", st.name.selected(), st.name.range()));
    }
    if st.error.is_some() || shown(rt, "rename-file-error") {
        return Err("opening Rename showed an error".into());
    }
    if !focused_within(rt, "rename-file-input") {
        return Err(format!("Rename opened without focus in its input (focus {:?})", rt.core().focused_key().map(|k| k.to_string())));
    }
    Ok(())
}

fn check_still_open_error(rt: &Rt) -> Result<(), String> {
    if !reader_desktop::rename::dialog_open(&rt.state) {
        return Err("Rename closed after an invalid or colliding name".into());
    }
    if !shown(rt, "rename-file-error") {
        return Err("rename-file-error was not presented".into());
    }
    Ok(())
}

// ---- The snapshots the host reads back -------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TabSnap {
    pub id: u64,
    pub path: String,
    pub title: String,
    pub pages: usize,
    pub current: usize,
    pub zoom_bits: u32,
    pub scroll_bits: [u32; 2],
    pub fit: String,
    pub dirty: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DialogSnap {
    pub tab_id: u64,
    pub orig_name: String,
    pub orig_ext: String,
    pub text: String,
    pub error_shown: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snap {
    pub tabs: Vec<TabSnap>,
    pub active: usize,
    pub dialog: Option<DialogSnap>,
    pub files: BTreeMap<String, u64>,
    pub recent: Vec<String>,
    pub a11y: Vec<String>,
}

fn snap_of(rt: &Rt, dir: &Path) -> Snap {
    let s = &rt.state;
    let tabs = s
        .tabs
        .iter()
        .map(|t| {
            let current = if t.view.layout.is_empty() { 0 } else { t.view.current_page(s.viewport) };
            TabSnap {
                id: t.id,
                path: file_name_str(&t.path),
                title: t.title.clone(),
                pages: t.doc.as_ref().map_or(0, |d| d.page_count()),
                current,
                zoom_bits: t.view.zoom().to_bits(),
                scroll_bits: [t.view.scroll[0].to_bits(), t.view.scroll[1].to_bits()],
                fit: t.view.fit.as_str().to_string(),
                dirty: t.edit.dirty(),
            }
        })
        .collect();
    let dialog = s.rename.as_deref().map(|st| DialogSnap {
        tab_id: st.tab_id,
        orig_name: st.orig_name.clone(),
        orig_ext: st.orig_ext.clone(),
        text: st.name.text.clone(),
        error_shown: shown(rt, "rename-file-error"),
    });
    let a11y = if dialog.is_some() {
        rt.a11y_audit()
            .iter()
            .map(|i| format!("{} key={:?} role={} detail={}", i.rule, i.key, i.role, i.detail))
            .collect()
    } else {
        Vec::new()
    };
    Snap {
        tabs,
        active: s.active,
        dialog,
        files: files_in(dir),
        recent: s.recent.iter().map(|p| file_name_str(p)).collect(),
        a11y,
    }
}

// ---- The actions -------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    ClickInactiveTab,
    ClickActiveTitle,
    DragActiveTitle,
    OpenViaCommand,
    CancelEsc,
    CancelButton,
    SubmitInvalid { kind: u8 },
    SubmitCollision { target: u8 },
    SubmitValid { n: u16, omit_ext: bool, via_button: bool },
    SubmitCaseOnly,
    RotatePage,
    ChangeView { kind: u8 },
    SaveActive,
    ReopenCurrent,
}

fn apply(rt: &mut Rt, action: &Action, bug: Option<&str>, dir: &Path) -> Result<Snap, String> {
    match action {
        Action::ClickInactiveTab => {
            if rt.state.tabs.len() != 2 {
                return Err(format!("expected two tabs, found {}", rt.state.tabs.len()));
            }
            let other = if rt.state.active == 0 { 1 } else { 0 };
            let id = rt.state.tabs[other].id;
            rt.try_click(&format!("t-{id}")).map_err(|e| format!("click inactive tab: {e}"))?;
            settle(rt);
            if rt.state.active != other {
                return Err(format!("clicking inactive tab {id} left active at {}", rt.state.active));
            }
            if bug == Some(BUG_INACTIVE_OPENS) {
                let id = rt.state.tabs[rt.state.active].id;
                rt.update(|s, tx| reader_desktop::rename::open_for_tab(s, id, tx));
                settle(rt);
            }
        }
        Action::ClickActiveTitle => {
            let id = rt.state.tabs.get(rt.state.active).ok_or("no active tab")?.id;
            rt.try_click(&format!("tab-title-{id}")).map_err(|e| format!("click active tab title: {e}"))?;
            settle(rt);
            rt.settle_all();
            rt.frame(FRAME);
            check_open(rt)?;
        }
        Action::OpenViaCommand => {
            let cmd = reader_desktop::commands::by_id("rename-file").ok_or("no rename-file command")?;
            if !cmd.is_enabled(&rt.state) {
                return Err("rename-file command is disabled".into());
            }
            rt.update(|s, tx| {
                if let Some(c) = reader_desktop::commands::by_id("rename-file") {
                    c.run(s, tx);
                }
            });
            settle(rt);
            rt.settle_all();
            rt.frame(FRAME);
            check_open(rt)?;
        }
        Action::DragActiveTitle => {
            if rt.state.tabs.len() != 2 {
                return Err(format!("expected two tabs, found {}", rt.state.tabs.len()));
            }
            let active = rt.state.active;
            let other = 1 - active;
            let active_id = rt.state.tabs[active].id;
            let other_id = rt.state.tabs[other].id;
            rt.settle_all();
            rt.frame(FRAME);
            let before: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
            let (tr, _) = rt.presented(&format!("tab-title-{active_id}")).ok_or_else(|| format!("no tab-title-{active_id}"))?;
            let (other_rect, _) = rt.presented(&format!("t-{other_id}")).ok_or_else(|| format!("no t-{other_id}"))?;
            let from_x = tr[0] + tr[2] * 0.5;
            let from_y = tr[1] + tr[3] * 0.5;
            let to_x = if active < other { other_rect[0] + other_rect[2] * 0.75 } else { other_rect[0] + other_rect[2] * 0.25 };
            rt.pointer_move(from_x, from_y);
            rt.pointer_down(from_x, from_y);
            rt.frame(FRAME);
            for step in 1..=8 {
                let t = step as f32 / 8.0;
                let x = from_x + (to_x - from_x) * t;
                rt.pointer_move(x, from_y);
                rt.frame(FRAME);
            }
            rt.pointer_up(to_x, from_y);
            settle(rt);
            if reader_desktop::rename::dialog_open(&rt.state) {
                return Err("dragging a tab title opened Rename".into());
            }
            let mut expected = before;
            let moved = expected.remove(active);
            expected.insert(other, moved);
            let order: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
            if order != expected {
                return Err(format!("dragging tab title left order {order:?}, expected {expected:?}"));
            }
            if rt.state.active != other || rt.state.tabs[rt.state.active].id != active_id {
                return Err(format!("dragging tab title changed the active tab: active {} (id {}), expected {active_id}", rt.state.active, rt.state.tabs.get(rt.state.active).map_or(0, |t| t.id)));
            }
        }
        Action::CancelEsc => {
            type_name(rt, CANCEL_NAME)?;
            key(rt, Key::Escape, Mods::default());
            settle(rt);
            if reader_desktop::rename::dialog_open(&rt.state) {
                return Err("Escape left Rename open".into());
            }
        }
        Action::CancelButton => {
            type_name(rt, CANCEL_NAME)?;
            rt.try_click("rename-file-cancel").map_err(|e| format!("Rename Cancel: {e}"))?;
            settle(rt);
            if reader_desktop::rename::dialog_open(&rt.state) {
                return Err("Cancel left Rename open".into());
            }
        }
        Action::SubmitInvalid { kind } => {
            let raw = invalid_raw(*kind).ok_or_else(|| format!("unknown invalid name kind {kind}"))?;
            type_name(rt, raw)?;
            submit(rt, false)?;
            check_still_open_error(rt)?;
            let st = rt.state.rename.as_ref().ok_or("Rename closed")?;
            if st.name.text != raw {
                return Err(format!("submitting an invalid name changed the field to {:?}", st.name.text));
            }
        }
        Action::SubmitCollision { target } => {
            let active = rt.state.active;
            let old = rt.state.tabs.get(active).ok_or("no active tab")?.path.clone();
            let (raw, existing) = match *target {
                0 => ("taken".to_string(), dir.join(TAKEN)),
                1 => {
                    let other = 1 - active;
                    let path = rt.state.tabs.get(other).ok_or("no other tab")?.path.clone();
                    let name = path.file_name().and_then(|n| n.to_str()).ok_or("other tab has no file name")?;
                    let (stem, _) = reader_desktop::rename::split_stem_ext(name);
                    (stem.to_string(), path)
                }
                _ => return Err(format!("unknown collision target {target}")),
            };
            type_name(rt, &raw)?;
            submit(rt, false)?;
            check_still_open_error(rt)?;
            if bug == Some(BUG_OVERWRITE) {
                std::fs::rename(&old, &existing).map_err(|e| format!("planted overwrite: {e}"))?;
            }
        }
        Action::SubmitValid { n, omit_ext, via_button } => {
            let active = rt.state.active;
            let tab = rt.state.tabs.get(active).ok_or("no active tab")?;
            let tab_id = tab.id;
            let old_path = tab.path.clone();
            let raw = valid_raw(*n, *omit_ext);
            let resolved = valid_resolved(*n, *omit_ext);
            type_name(rt, &raw)?;
            if shown(rt, "rename-file-error") {
                return Err(format!("valid name {raw:?} showed an error before Submit"));
            }
            submit(rt, *via_button)?;
            if reader_desktop::rename::dialog_open(&rt.state) {
                return Err("Submit left Rename open for a valid name".into());
            }
            let idx = rt.state.tabs.iter().position(|t| t.id == tab_id).ok_or("renamed tab disappeared")?;
            let expected_path = old_path.parent().ok_or("old path has no parent")?.join(&resolved);
            let (path, title, dirty) = {
                let tab = rt.state.tabs.get(idx).ok_or("renamed tab missing")?;
                (tab.path.clone(), tab.title.clone(), tab.edit.dirty())
            };
            if path != expected_path {
                return Err(format!("tab path is {:?}, expected {:?}", path, expected_path));
            }
            if title != resolved {
                return Err(format!("tab title is {title:?}, expected {resolved:?}"));
            }
            if old_path.exists() {
                return Err(format!("old file {} still exists", old_path.display()));
            }
            if !expected_path.exists() {
                return Err(format!("renamed file {} is missing", expected_path.display()));
            }
            if bug == Some(BUG_DROPS_DIRTY) && dirty {
                if !reader_desktop::edit::save(&mut rt.state, idx, None) {
                    return Err("planted save failed".into());
                }
                settle(rt);
            }
        }
        Action::SubmitCaseOnly => {
            let active = rt.state.active;
            let tab = rt.state.tabs.get(active).ok_or("no active tab")?;
            let tab_id = tab.id;
            let old_path = tab.path.clone();
            let old_name = old_path.file_name().and_then(|n| n.to_str()).ok_or("active tab has no file name")?.to_string();
            let new_name = flip_first_case(&old_name);
            if new_name == old_name {
                return Err(format!("{old_name:?} has no cased first letter"));
            }
            type_name(rt, &new_name)?;
            if shown(rt, "rename-file-error") {
                return Err(format!("case-only name {new_name:?} showed an error before Submit"));
            }
            submit(rt, false)?;
            if reader_desktop::rename::dialog_open(&rt.state) {
                return Err("case-only Submit left Rename open".into());
            }
            let idx = rt.state.tabs.iter().position(|t| t.id == tab_id).ok_or("case-only tab disappeared")?;
            let expected_path = old_path.parent().ok_or("old path has no parent")?.join(&new_name);
            let (path, title) = {
                let tab = rt.state.tabs.get(idx).ok_or("case-only tab missing")?;
                (tab.path.clone(), tab.title.clone())
            };
            if path != expected_path || title != new_name {
                return Err(format!("case-only rename left path {:?} title {title:?}, expected {new_name:?}", path));
            }
            let names: Vec<String> = std::fs::read_dir(dir)
                .map_err(|e| format!("read_dir: {e}"))?
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect();
            if !names.iter().any(|n| n == &new_name) {
                return Err(format!("read_dir lacks exact {new_name:?}: {names:?}"));
            }
            if names.iter().any(|n| n == &old_name) {
                return Err(format!("read_dir still lists old {old_name:?} after case-only rename: {names:?}"));
            }
        }
        Action::RotatePage => {
            rt.state.go_to_page(0, None);
            settle(rt);
            reader_desktop::edit::rotate(&mut rt.state, 90);
            settle(rt);
            let tab = rt.state.tab().ok_or("no active tab")?;
            if !tab.edit.dirty() {
                return Err("rotating page 0 left the tab clean".into());
            }
        }
        Action::ChangeView { kind } => {
            let id = match *kind {
                0 => "zoom-in",
                1 => "zoom-out",
                2 => "fit-page",
                3 => "next-page",
                _ => return Err(format!("unknown ChangeView kind {kind}")),
            };
            let cmd = reader_desktop::commands::by_id(id).ok_or_else(|| format!("no {id} command"))?;
            if !cmd.is_enabled(&rt.state) {
                return Err(format!("{id} is disabled"));
            }
            rt.update(move |s, tx| {
                if let Some(c) = reader_desktop::commands::by_id(id) {
                    c.run(s, tx);
                }
            });
            settle(rt);
        }
        Action::SaveActive => {
            let active = rt.state.active;
            let tab = rt.state.tabs.get(active).ok_or("no active tab")?;
            if !tab.edit.dirty() {
                return Err("SaveActive on a clean tab".into());
            }
            let id = tab.id;
            let path = tab.path.clone();
            if !reader_desktop::edit::save(&mut rt.state, active, None) {
                return Err("save returned false".into());
            }
            settle(rt);
            let tab = rt.state.tabs.iter().find(|t| t.id == id).ok_or("saved tab disappeared")?;
            if tab.edit.dirty() {
                return Err("save left the tab dirty".into());
            }
            if tab.path != path {
                return Err(format!("save changed tab path {:?} -> {:?}", path, tab.path));
            }
            if !path.exists() {
                return Err(format!("save did not leave {}", path.display()));
            }
        }
        Action::ReopenCurrent => {
            let before: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
            let active_id = rt.state.tabs.get(rt.state.active).map(|t| t.id).ok_or("no active tab")?;
            let path = rt.state.tab().ok_or("no active tab")?.path.clone();
            rt.state.open_path(path);
            settle(rt);
            let after: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
            if after != before {
                return Err(format!("reopening the current path changed tabs {before:?} -> {after:?}"));
            }
            if rt.state.tabs.get(rt.state.active).map(|t| t.id) != Some(active_id) {
                return Err("reopening the current path changed the active tab".into());
            }
        }
    }
    rt.settle_all();
    rt.frame(FRAME);
    Ok(snap_of(rt, dir))
}

pub struct RenameTabHost;

impl Host for RenameTabHost {
    type App = Desktop;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        for (name, bytes) in fixtures() {
            std::fs::write(dir.join(name), bytes).map_err(|e| Failure::assert("fixture", e.to_string()))?;
        }
        let setup_dir = dir.clone();
        let app = Desktop::start(dir)?;
        app.run(move |rt| {
            rt.state.open_path(setup_dir.join(ALPHA));
            settle(rt);
            rt.state.open_path(setup_dir.join(BETA));
            settle(rt);
            for _ in 0..600 {
                if rt.state.tabs.len() == 2 && rt.state.tabs.iter().all(|t| t.doc.is_some()) {
                    break;
                }
                rt.frame(FRAME);
                std::thread::yield_now();
            }
            if rt.state.tabs.len() != 2 || rt.state.tabs.iter().any(|t| t.doc.is_none()) {
                return Err("the two fixtures did not open into loaded tabs".into());
            }
            let names: Vec<String> = rt.state.tabs.iter().map(|t| file_name_str(&t.path)).collect();
            if names != vec![ALPHA.to_string(), BETA.to_string()] {
                return Err(format!("tabs opened in the wrong order: {names:?}"));
            }
            rt.state.activate(0);
            settle(rt);
            // Both had been closed earlier, so the open files still sit in the recent list: a
            // rename must move their entries in place.
            let paths: Vec<PathBuf> = rt.state.tabs.iter().map(|t| t.path.clone()).collect();
            rt.state.recent = vec![paths[1].clone(), paths[0].clone()];
            let _ = snap_of(rt, &setup_dir);
            Ok(super::Snap::default())
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let bug = ctx.bug.clone();
        let dir = app.dir.clone();
        run_snap(app, move |rt| apply(rt, &action, bug.as_deref(), &dir)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &Desktop, _ctx: &HostCtx) -> Option<Snap> {
        let dir = app.dir.clone();
        run_snap(app, move |rt| Ok(snap_of(rt, &dir))).ok()
    }
}

fn run_snap<F>(app: &Desktop, f: F) -> Result<Snap, String>
where
    F: FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    app.run(move |rt| {
        let out = f(rt)?;
        let _ = tx.send(out);
        Ok(super::Snap::default())
    })?;
    rx.recv().map_err(|e| format!("rename-tab host reply dropped: {e}"))
}

// ---- The model -------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewM {
    pub current: usize,
    pub zoom: u32,
    pub scroll: [u32; 2],
    pub fit: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TabM {
    pub doc: u8,
    pub id: Option<u64>,
    pub name: String,
    /// Rotations applied in memory, modulo four.
    pub rot: u8,
    /// Rotations the file on disk holds.
    pub saved_rot: u8,
    pub view: Option<ViewM>,
}

impl TabM {
    fn new(doc: u8, name: &str) -> TabM {
        TabM { doc, id: None, name: name.to_string(), rot: 0, saved_rot: 0, view: None }
    }
    fn dirty(&self) -> bool {
        self.rot != self.saved_rot
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogM {
    pub tab: usize,
    pub orig_name: String,
    pub orig_ext: String,
    pub text: String,
    pub error: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Model {
    pub tabs: Vec<TabM>,
    pub active: usize,
    pub dialog: Option<DialogM>,
    pub files: BTreeMap<String, u64>,
    pub recent: Vec<String>,
    pub next_name: u16,
}

impl Model {
    fn initial() -> Model {
        let mut files = BTreeMap::new();
        for (name, bytes) in fixtures() {
            files.insert(name.to_string(), hash_bytes(&bytes));
        }
        Model {
            tabs: vec![TabM::new(0, ALPHA), TabM::new(1, BETA)],
            active: 0,
            dialog: None,
            files,
            recent: vec![BETA.to_string(), ALPHA.to_string()],
            next_name: 1,
        }
    }
    fn active_tab(&self) -> &TabM {
        &self.tabs[self.active]
    }
    fn active_tab_mut(&mut self) -> &mut TabM {
        let a = self.active;
        &mut self.tabs[a]
    }
}

pub struct RenameTab;

fn fail(name: &str, msg: impl std::fmt::Display) -> Failure {
    Failure::assert(name, msg.to_string())
}

fn files_diff(expected: &BTreeMap<String, u64>, got: &BTreeMap<String, u64>) -> String {
    let mut names: Vec<String> = expected.keys().cloned().chain(got.keys().cloned()).collect();
    names.sort();
    names.dedup();
    let mut out = Vec::new();
    for name in names {
        match (expected.get(&name), got.get(&name)) {
            (Some(e), Some(g)) if e != g => out.push(format!("{name}: bytes {e:x} became {g:x}")),
            (Some(e), None) => out.push(format!("{name}: missing (was {e:x})")),
            (None, Some(g)) => out.push(format!("{name}: unexpected ({g:x})")),
            _ => {}
        }
    }
    out.join("; ")
}

impl Test for RenameTab {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Rename an open file from its tab title or command on two real PDFs: the preselected stem, cancel, invalid and colliding names, fresh names with and without the extension, case-only, view and dirty preservation, saved bytes moved untouched, recents, no duplicate on reopen, drag reorder without opening Rename, clean a11y".into()),
            max_steps: Some(12),
            bug: Some(BUG_OVERWRITE.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, RenameTabHost)
    }

    fn state(&self) -> Model {
        Model::initial()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m: &Model = w.state;
        let mut c = Vec::new();
        if m.dialog.is_some() {
            c.push(Choice::exact(SubmitCollision { target: 0 }).weight(30));
            c.push(Choice::exact(SubmitCollision { target: 1 }).weight(12));
            let n = m.next_name;
            c.push(Choice::exact(SubmitValid { n, omit_ext: true, via_button: false }).weight(3));
            c.push(Choice::exact(SubmitValid { n, omit_ext: true, via_button: true }).weight(2));
            c.push(Choice::exact(SubmitValid { n, omit_ext: false, via_button: false }).weight(2));
            c.push(Choice::exact(SubmitValid { n, omit_ext: false, via_button: true }).weight(2));
            if flip_first_case(&m.active_tab().name) != m.active_tab().name {
                c.push(Choice::exact(SubmitCaseOnly).weight(2));
            }
            for kind in 0..4u8 {
                c.push(Choice::exact(SubmitInvalid { kind }).weight(1));
            }
            c.push(Choice::exact(CancelEsc).weight(1));
            c.push(Choice::exact(CancelButton).weight(1));
            return c;
        }
        let active = m.active_tab();
        c.push(Choice::exact(ClickActiveTitle).weight(6));
        c.push(Choice::exact(OpenViaCommand).weight(4));
        c.push(Choice::exact(ClickInactiveTab).weight(4));
        c.push(Choice::exact(DragActiveTitle).weight(2));
        if (active.rot + 1) % 4 != active.saved_rot {
            c.push(Choice::exact(RotatePage).weight(3));
        }
        for kind in 0..4u8 {
            c.push(Choice::exact(ChangeView { kind }).weight(2));
        }
        if active.dirty() {
            c.push(Choice::exact(SaveActive).weight(5));
        }
        c.push(Choice::exact(ReopenCurrent).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, Model>, a: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &a {
            Action::ClickInactiveTab => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "click inactive tab while Rename is open"));
                }
                if m.tabs.len() != 2 {
                    return Err(fail("rename/state", "expected two tabs"));
                }
                m.active = 1 - m.active;
            }
            Action::ClickActiveTitle | Action::OpenViaCommand => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "Rename is already open"));
                }
                let name = m.active_tab().name.clone();
                let (_, ext) = reader_desktop::rename::split_stem_ext(&name);
                m.dialog = Some(DialogM { tab: m.active, orig_name: name.clone(), orig_ext: ext.to_string(), text: name, error: false });
            }
            Action::DragActiveTitle => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "drag tab title while Rename is open"));
                }
                if m.tabs.len() != 2 {
                    return Err(fail("rename/state", "expected two tabs"));
                }
                let active = m.active;
                let other = 1 - active;
                let tab = m.tabs.remove(active);
                m.tabs.insert(other, tab);
                m.active = other;
            }
            Action::CancelEsc | Action::CancelButton => {
                if m.dialog.is_none() {
                    return Err(fail("rename/state", "cancel without an open Rename"));
                }
                m.dialog = None;
            }
            Action::SubmitInvalid { kind } => {
                let raw = invalid_raw(*kind).ok_or_else(|| fail("rename/invalid", format!("unknown invalid kind {kind}")))?;
                let active = m.active;
                let d = m.dialog.as_mut().ok_or_else(|| fail("rename/state", "Submit without an open Rename"))?;
                if d.tab != active {
                    return Err(fail("rename/state", "Rename is for another tab"));
                }
                d.text = raw.to_string();
                d.error = true;
            }
            Action::SubmitCollision { target } => {
                let raw = match *target {
                    0 => "taken".to_string(),
                    1 => {
                        let other = 1 - m.active;
                        let name = m.tabs.get(other).ok_or_else(|| fail("rename/state", "no other tab"))?.name.clone();
                        let (stem, _) = reader_desktop::rename::split_stem_ext(&name);
                        stem.to_string()
                    }
                    _ => return Err(fail("rename/collision", format!("unknown collision target {target}"))),
                };
                let active = m.active;
                let d = m.dialog.as_mut().ok_or_else(|| fail("rename/state", "Submit without an open Rename"))?;
                if d.tab != active {
                    return Err(fail("rename/state", "Rename is for another tab"));
                }
                d.text = raw;
                d.error = true;
            }
            Action::SubmitValid { n, omit_ext, .. } => {
                let resolved = valid_resolved(*n, *omit_ext);
                {
                    let active = m.active;
                    let d = m.dialog.as_ref().ok_or_else(|| fail("rename/state", "Submit without an open Rename"))?;
                    if d.tab != active {
                        return Err(fail("rename/state", "Rename is for another tab"));
                    }
                }
                let old = m.active_tab().name.clone();
                if m.files.contains_key(&resolved) {
                    return Err(fail("rename/name", format!("{resolved} is already a file")));
                }
                let hash = *m.files.get(&old).ok_or_else(|| fail("rename/files", format!("{old} is not on disk")))?;
                m.files.remove(&old);
                m.files.insert(resolved.clone(), hash);
                rename_recent(&mut m.recent, &old, &resolved);
                m.active_tab_mut().name = resolved;
                m.next_name = m.next_name.max(n.saturating_add(1));
                m.dialog = None;
            }
            Action::SubmitCaseOnly => {
                {
                    let active = m.active;
                    let d = m.dialog.as_ref().ok_or_else(|| fail("rename/state", "Submit without an open Rename"))?;
                    if d.tab != active {
                        return Err(fail("rename/state", "Rename is for another tab"));
                    }
                }
                let old = m.active_tab().name.clone();
                let new = flip_first_case(&old);
                if new == old {
                    return Err(fail("rename/name", format!("{old} has no cased first letter")));
                }
                if m.files.contains_key(&new) {
                    return Err(fail("rename/name", format!("{new} is already a file")));
                }
                let hash = *m.files.get(&old).ok_or_else(|| fail("rename/files", format!("{old} is not on disk")))?;
                m.files.remove(&old);
                m.files.insert(new.clone(), hash);
                rename_recent(&mut m.recent, &old, &new);
                m.active_tab_mut().name = new;
                m.dialog = None;
            }
            Action::RotatePage => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "rotate while Rename is open"));
                }
                let tab = m.active_tab_mut();
                let next = (tab.rot + 1) % 4;
                if next == tab.saved_rot {
                    return Err(fail("rename/state", "rotate back to the saved rotation"));
                }
                tab.rot = next;
            }
            Action::ChangeView { kind } => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "change view while Rename is open"));
                }
                if *kind > 3 {
                    return Err(fail("rename/view", format!("unknown view change {kind}")));
                }
            }
            Action::SaveActive => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "save while Rename is open"));
                }
                let tab = m.active_tab_mut();
                if !tab.dirty() {
                    return Err(fail("rename/state", "save a clean tab"));
                }
                tab.saved_rot = tab.rot;
            }
            Action::ReopenCurrent => {
                if m.dialog.is_some() {
                    return Err(fail("rename/state", "reopen while Rename is open"));
                }
            }
        }
        w.send(HOST, a);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let a: Action = sent.decode()?;
        let s: Snap = serde_json::from_value(reply).map_err(|e| fail("reply", e))?;
        let m = &mut *w.state;
        if s.tabs.len() != m.tabs.len() {
            return Err(fail("rename/tabs", format!("{} tabs, the model {}", s.tabs.len(), m.tabs.len())));
        }
        if s.active != m.active {
            return Err(fail("rename/active", format!("active tab {}, the model {}", s.active, m.active)));
        }
        let view_changes = matches!(&a, Action::ChangeView { .. } | Action::RotatePage);
        for (i, (tm, st)) in m.tabs.iter_mut().zip(&s.tabs).enumerate() {
            if let Some(id) = tm.id {
                if st.id != id {
                    return Err(fail("rename/tab-id", format!("tab {i} id {} is not {id}", st.id)));
                }
            } else {
                tm.id = Some(st.id);
            }
            if st.pages != 2 {
                return Err(fail("rename/pages", format!("tab {i} ({}) has {} pages, expected 2", st.path, st.pages)));
            }
            if st.path != tm.name {
                return Err(fail("rename/path", format!("tab {i} path {:?}, the model {:?}", st.path, tm.name)));
            }
            if st.title != tm.name {
                return Err(fail("rename/title", format!("tab {i} title {:?}, expected {:?}", st.title, tm.name)));
            }
            if st.dirty != tm.dirty() {
                return Err(fail("rename/dirty", format!("tab {i} ({}) dirty {}, the model {}", st.path, st.dirty, tm.dirty())));
            }
            let got = ViewM { current: st.current, zoom: st.zoom_bits, scroll: st.scroll_bits, fit: st.fit.clone() };
            if tm.view.is_none() || view_changes {
                tm.view = Some(got);
            } else if tm.view.as_ref() != Some(&got) {
                return Err(fail("rename/view", format!("tab {i} ({}) view moved from {:?} to {got:?}", st.path, tm.view)));
            }
        }
        match (&m.dialog, &s.dialog) {
            (None, None) => {}
            (Some(d), Some(sd)) => {
                if d.tab != m.active {
                    return Err(fail("rename/dialog", "Rename is for a tab that is no longer active"));
                }
                if Some(sd.tab_id) != s.tabs.get(m.active).map(|t| t.id) {
                    return Err(fail("rename/dialog", format!("Rename is for tab {}, active is tab {:?}", sd.tab_id, s.tabs.get(m.active).map(|t| t.id))));
                }
                if sd.orig_name != d.orig_name || sd.orig_ext != d.orig_ext {
                    return Err(fail("rename/dialog", format!("Rename is for {:?}{:?}, expected {:?}{:?}", sd.orig_name, sd.orig_ext, d.orig_name, d.orig_ext)));
                }
                if sd.text != d.text {
                    return Err(fail("rename/dialog", format!("Rename field holds {:?}, the model {:?}", sd.text, d.text)));
                }
                if sd.error_shown != d.error {
                    return Err(fail("rename/error", format!("rename-file-error shown {}, the model {}", sd.error_shown, d.error)));
                }
            }
            (None, Some(sd)) => {
                return Err(fail("rename/dialog-unexpected", format!("Rename is open for tab {} ({:?}) but the model has no dialog", sd.tab_id, sd.text)));
            }
            (Some(d), None) => {
                return Err(fail("rename/dialog-missing", format!("Rename for {:?} is closed, the model has it open", d.orig_name)));
            }
        }
        if s.dialog.is_some() && !s.a11y.is_empty() {
            return Err(fail("rename/a11y", format!("a11y_audit while Rename is open: {:?}", s.a11y)));
        }
        if matches!(&a, Action::SaveActive) {
            let active_name = m.tabs[m.active].name.clone();
            let old_hash = *m.files.get(&active_name).ok_or_else(|| fail("rename/files", format!("{active_name} is missing from the model")))?;
            if s.files.len() != m.files.len() {
                return Err(fail("rename/files", files_diff(&m.files, &s.files)));
            }
            for (name, hash) in &m.files {
                if name == &active_name {
                    continue;
                }
                if s.files.get(name) != Some(hash) {
                    return Err(fail("rename/files", files_diff(&m.files, &s.files)));
                }
            }
            let new_hash = *s.files.get(&active_name).ok_or_else(|| fail("rename/files", files_diff(&m.files, &s.files)))?;
            if new_hash == old_hash {
                return Err(fail("rename/save", format!("saving {active_name} left its bytes unchanged")));
            }
            m.files.insert(active_name, new_hash);
        } else if s.files != m.files {
            return Err(fail("rename/files", files_diff(&m.files, &s.files)));
        }
        if s.recent != m.recent {
            return Err(fail("rename/recents", format!("recent files {:?}, the model {:?}", s.recent, m.recent)));
        }
        Ok(())
    }
}
