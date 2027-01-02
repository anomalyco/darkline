//! Renaming an open file in place on disk (macOS, Windows and Linux).
//!
//! The browser build (`not(feature = "fs")`) holds opened files in page memory without a local
//! filesystem path to rename in place, so Rename is hidden there (see `docs/plans.md`).

use crate::app::App;
use crate::tab::Tab;
use rune::{El, TextEdit, Tx};
use rune_kit::Kit;
#[cfg(feature = "fs")]
use reader_i18n::t;
#[cfg(feature = "fs")]
use rune_kit::{Button, ButtonVariant, TextInput};
#[cfg(feature = "fs")]
use std::path::Path;

/// State of the open Rename dialog, boxed on `App` to keep `App` compact on the stack.
pub struct State {
    pub tab_id: u64,
    pub orig_name: String,
    pub orig_ext: String,
    pub name: TextEdit,
    /// Submit-time error (collision, missing file, permission denied, I/O error). Cleared as soon
    /// as the user edits the field; syntax errors are derived live from `name.text`.
    pub error: Option<String>,
}

/// Whether the Rename dialog is currently open.
pub fn dialog_open(s: &App) -> bool {
    cfg!(feature = "fs") && s.rename.as_ref().is_some_and(|st| s.tabs.iter().any(|t| t.id == st.tab_id))
}

/// Whether the active tab can be renamed on disk.
///
/// Performs no filesystem I/O because menus and the tab bar query it every frame.
pub fn can_rename(s: &App) -> bool {
    s.tab().is_some_and(|t| can_rename_tab(s, t))
}

/// Whether `tab` refers to a real, user-owned file on disk that can be renamed in place.
///
/// Excludes Start tabs, untitled cache-backed documents, tabs without a loaded document, the
/// built-in sample copy, and non-`fs` (browser) builds. Performs no filesystem I/O.
pub fn can_rename_tab(s: &App, tab: &Tab) -> bool {
    #[cfg(not(feature = "fs"))]
    {
        let _ = (s, tab);
        false
    }
    #[cfg(feature = "fs")]
    {
        !tab.start
            && !tab.edit.untitled
            && tab.doc.is_some()
            && !tab.path.as_os_str().is_empty()
            && tab.path.file_name().is_some()
            && !crate::start::is_sample_path(s, &tab.path)
    }
}

/// Clear the dialog if the tab being renamed is closed.
pub fn on_tab_closed(s: &mut App, tab_id: u64) {
    if s.rename.as_ref().is_some_and(|st| st.tab_id == tab_id) {
        s.rename = None;
    }
}

/// Command entry point (`File ▸ Rename…` and the command palette).
pub fn open_command(s: &mut App, tx: &mut Tx) {
    if let Some(id) = s.tab().map(|t| t.id) {
        open_for_tab(s, id, tx);
    }
}

/// Open the Rename dialog for `tab_id`, focusing the input with its stem (everything before the
/// final extension) preselected.
pub fn open_for_tab(s: &mut App, tab_id: u64, _tx: &mut Tx) {
    #[cfg(not(feature = "fs"))]
    {
        let _ = (s, tab_id);
    }
    #[cfg(feature = "fs")]
    {
        let Some(tab) = s.tabs.iter().find(|t| t.id == tab_id) else { return };
        if !can_rename_tab(s, tab) {
            return;
        }
        let Some(orig_name) = tab.path.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
        let (stem, ext) = split_stem_ext(&orig_name);
        let stem_len = stem.len();
        let orig_ext = ext.to_owned();
        let mut name = TextEdit::new(orig_name.clone());
        // `TextEdit::set_selection` takes UTF-8 byte offsets; `split_stem_ext` splits on ASCII `.`.
        name.set_selection(0, stem_len);
        crate::link_preview::dismiss(s);
        s.rename = Some(Box::new(State { tab_id, orig_name, orig_ext, name, error: None }));
    }
}

/// Close the Rename dialog without changing the file or tab.
pub fn cancel(s: &mut App) {
    s.rename = None;
}

/// Split a file name into `(stem, ext)` where `ext` includes the leading `.` (or is empty).
///
/// A leading dot alone (`.hidden`) is treated as part of the stem, and a trailing dot (`name.`)
/// has no extension. Multi-dot names (`report.2026.pdf`) keep everything before the last dot in
/// the stem (`report.2026`).
#[cfg(any(feature = "fs", test))]
pub fn split_stem_ext(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < file_name.len() => (&file_name[..dot], &file_name[dot..]),
        _ => (file_name, ""),
    }
}

#[cfg(any(feature = "fs", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    Characters(String),
    Reserved(String),
    TrailingDotOrSpace,
}

#[cfg(feature = "fs")]
impl NameError {
    fn message(&self) -> String {
        match self {
            NameError::Empty => t::mobile_name_empty().to_string(),
            NameError::Characters(chars) => t::mobile_name_characters(chars),
            NameError::Reserved(name) => t::rename_file_reserved(name),
            NameError::TrailingDotOrSpace => t::rename_file_trailing().to_string(),
        }
    }
}

/// Validate `raw` and return the resolved file name, preserving `orig_ext` when the user omits it.
#[cfg(feature = "fs")]
pub fn validate_name(raw: &str, orig_ext: &str) -> Result<String, NameError> {
    validate_name_for(raw, orig_ext, cfg!(windows))
}

#[cfg(any(feature = "fs", test))]
pub fn validate_name_for(raw: &str, orig_ext: &str, windows: bool) -> Result<String, NameError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NameError::Empty);
    }
    if windows && raw.ends_with(['.', ' ']) {
        return Err(NameError::TrailingDotOrSpace);
    }
    let candidate = if windows { raw.trim_start() } else { trimmed };

    let mut bad: Vec<String> = Vec::new();
    for ch in candidate.chars() {
        let hidden = ch == '\0' || ch.is_control() || is_format_control(ch);
        let forbidden = ch == '/'
            || ch == '\\'
            || hidden
            || (windows && matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|'));
        if forbidden {
            let shown = if hidden { "␀".to_string() } else { ch.to_string() };
            if !bad.contains(&shown) {
                bad.push(shown);
            }
        }
    }
    if !bad.is_empty() {
        return Err(NameError::Characters(bad.join(" ")));
    }

    if candidate == "." || candidate == ".." {
        return Err(NameError::Reserved(candidate.to_string()));
    }

    // Preserve the original extension if the user omitted it (case-insensitive check so renaming
    // `report.pdf` to `report.PDF` keeps the requested casing).
    let has_orig_ext = !orig_ext.is_empty()
        && candidate.len() >= orig_ext.len()
        && candidate.is_char_boundary(candidate.len() - orig_ext.len())
        && candidate[candidate.len() - orig_ext.len()..].eq_ignore_ascii_case(orig_ext);

    let stem_part = if has_orig_ext { &candidate[..candidate.len() - orig_ext.len()] } else { candidate };
    let stem_trimmed = stem_part.trim();
    if stem_trimmed.is_empty() {
        return Err(NameError::Empty);
    }
    if stem_trimmed == "." || stem_trimmed == ".." {
        return Err(NameError::Reserved(stem_trimmed.to_string()));
    }

    let resolved = if has_orig_ext || orig_ext.is_empty() {
        candidate.to_string()
    } else {
        format!("{candidate}{orig_ext}")
    };

    if windows && resolved.ends_with(['.', ' ']) {
        return Err(NameError::TrailingDotOrSpace);
    }

    // Windows treats reserved device names as invalid regardless of extension (e.g. `CON.pdf`,
    // `nul.2026.pdf`). Reject them everywhere so renamed files stay portable across desktops.
    let device = resolved.split('.').next().unwrap_or("").trim_end_matches(' ');
    if is_windows_reserved(device) {
        return Err(NameError::Reserved(device.to_string()));
    }

    Ok(resolved)
}

/// Bidi overrides/isolates and zero-width format controls (`Cf`) that can spoof a displayed file
/// extension or produce a visually empty name (matching mobile rename and `nav.rs`).
#[cfg(any(feature = "fs", test))]
fn is_format_control(ch: char) -> bool {
    matches!(ch as u32, 0x061C | 0x180E | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFEFF)
}

/// Compare two open-tab paths for collision, ignoring Windows verbatim `\\?\` prefixes and
/// ASCII/Unicode case on Windows and macOS (whose default volumes are case-insensitive).
#[cfg(feature = "fs")]
fn paths_collide(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let norm = |p: &Path| {
            let s = p.to_string_lossy();
            #[cfg(windows)]
            let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase();
            #[cfg(not(windows))]
            let s = s.to_lowercase();
            s
        };
        norm(a) == norm(b)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    false
}

#[cfg(any(feature = "fs", test))]
fn is_windows_reserved(base: &str) -> bool {
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Commit the pending rename from the dialog.
#[cfg(feature = "fs")]
pub fn commit(s: &mut App, tx: &mut Tx) {
    let Some((tab_id, orig_name, orig_ext, raw)) =
        s.rename.as_ref().map(|st| (st.tab_id, st.orig_name.clone(), st.orig_ext.clone(), st.name.text.clone()))
    else {
        return;
    };
    let Some(tab_idx) = s.tabs.iter().position(|t| t.id == tab_id) else {
        s.rename = None;
        return;
    };
    if !can_rename_tab(s, &s.tabs[tab_idx]) {
        s.rename = None;
        return;
    }

    let resolved = match validate_name(&raw, &orig_ext) {
        Ok(name) => name,
        Err(e) => {
            if let Some(st) = s.rename.as_mut() {
                st.error = Some(e.message());
            }
            return;
        }
    };

    // Unchanged name: close without touching disk or announcing a rename.
    if resolved == orig_name {
        s.rename = None;
        return;
    }

    let old_path = s.tabs[tab_idx].path.clone();
    let parent = old_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let target = parent.join(&resolved);
    let case_only = resolved.to_lowercase() == orig_name.to_lowercase();

    // Refuse colliding with another open tab's path in any window (even if its file was removed externally).
    if s.all_tabs().any(|t| !t.start && !t.edit.untitled && !paths_collide(&t.path, &old_path) && paths_collide(&t.path, &target)) {
        if let Some(st) = s.rename.as_mut() {
            st.error = Some(t::mobile_name_taken(&resolved));
        }
        return;
    }

    let new_path = match crate::files::rename_file(&old_path, &target, case_only) {
        Ok(path) => path,
        Err(e) => {
            let msg = match e.kind() {
                std::io::ErrorKind::AlreadyExists => t::mobile_name_taken(&resolved),
                std::io::ErrorKind::NotFound => t::open_missing().to_string(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => t::rename_file_denied().to_string(),
                _ => {
                    tracing::warn!("can't rename {} to {}: {e}", old_path.display(), target.display());
                    t::rename_file_failed().to_string()
                }
            };
            if let Some(st) = s.rename.as_mut() {
                st.error = Some(msg);
            }
            return;
        }
    };

    let new_name = new_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(resolved);
    apply_renamed(s, &old_path, &new_path, &new_name, tx);
    s.rename = None;
}

/// Synchronize every in-app reference from `old_path` to `new_path` without saving dirty edits or
/// altering reading state (page, scroll, zoom, fit, split pane, selection, outline, undo history).
#[cfg(feature = "fs")]
fn apply_renamed(s: &mut App, old_path: &Path, new_path: &Path, new_name: &str, tx: &mut Tx) {
    crate::edit::document::move_password(old_path, new_path);
    // Re-bookmark while `old_path`'s active security-scoped handle is still held on the tab (MAS).
    let scope_saved = crate::files::remember_renamed_scope(old_path, new_path);
    let stamp = crate::files::watch::Stamp::read(new_path);

    // Update the renamed tab and any duplicate tab in any window pointing at the exact same file
    // on disk; every other tab stays untouched.
    let mut affected_ids: Vec<u64> = Vec::new();
    crate::windows::for_each_window(s, |s| {
        let mut renamed_here: Vec<u64> = Vec::new();
        for tab in s.tabs.iter_mut() {
            if tab.start || tab.edit.untitled || tab.path != old_path {
                continue;
            }
            tab.title = new_name.to_owned();
            tab.path = new_path.to_path_buf();
            tab._scope = crate::files::acquire_scope(new_path);
            if let Some(ed) = tab.edit.editor.as_mut() {
                ed.doc.moved(new_path);
            }
            // Replacing the inbox drops the old watcher entry and seeds the new one with the
            // current stamp so our own rename never triggers an external-change reload prompt.
            s.watcher.follow(tab, stamp);
            renamed_here.push(tab.id);
        }
        for &id in &renamed_here {
            s.note_renamed(id, old_path, new_path);
        }
        affected_ids.extend(renamed_here);
    });
    if !affected_ids.is_empty() {
        crate::recovery::renamed(s, &affected_ids, old_path);
    }

    for (id, p) in &mut s.deferred {
        if *p == old_path && affected_ids.contains(id) {
            *p = new_path.to_path_buf();
        }
    }

    crate::recents::rename(s, old_path, new_path);

    if s.folds.iter().any(|f| f.path == old_path) {
        s.folds.retain(|f| f.path != new_path);
        for f in &mut s.folds {
            if f.path == old_path {
                f.path = new_path.to_path_buf();
            }
        }
    }

    if s.reading_docs.iter().any(|p| p == old_path) {
        s.reading_docs.retain(|p| p != new_path);
        for p in &mut s.reading_docs {
            if p == old_path {
                *p = new_path.to_path_buf();
            }
        }
    }

    crate::synctex::on_tab_closed(old_path, false);
    for &id in &affected_ids {
        crate::synctex::on_doc_reloaded(s, id);
    }

    if scope_saved {
        crate::files::forget_scope(old_path);
    }
    s.mark_dirty();
    crate::menu::refresh();
    tx.announce(t::rename_file_done(new_name), rune::LiveRegion::Polite);
}

/// The Rename modal dialog, mounted in `lib.rs` over the window's other layers.
pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    #[cfg(not(feature = "fs"))]
    {
        let _ = (s, k, layer);
    }
    #[cfg(feature = "fs")]
    {
        let Some(st) = s.rename.as_deref() else { return };
        if !s.tabs.iter().any(|t| t.id == st.tab_id) {
            return;
        }
        let live_error = validate_name(&st.name.text, &st.orig_ext).err().map(|e| e.message());
        let error = st.error.clone().or(live_error);

        let input = TextInput::new(&st.name)
            .label(t::mobile_file_name())
            .width(None)
            .autofocus()
            .invalid(error.is_some())
            // Fallible lens so queued input or focus sync after close never resurrects the dialog.
            .on_edit_opt(|s: &mut App| s.rename.as_deref_mut().map(|st| &mut st.name))
            .on_change(|s: &mut App, _: &mut Tx| {
                if let Some(st) = s.rename.as_mut() {
                    st.error = None;
                }
            })
            .on_submit(commit);

        let mut body = rune::col()
            .w_full()
            .px(16.0)
            .pb(4.0)
            .gap(8.0)
            .child(input.build(k).key("rename-file-input").w_full());
        if let Some(words) = error {
            body = body.child(crate::chrome::inline_error("rename-file-error", words, k));
        }

        // Keep Apply enabled even when the field is invalid (DESIGN.md: no greyed-out buttons);
        // submitting shows/keeps the inline error and leaves the dialog open.
        let actions = rune::row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .justify_end()
            .child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .on_press(cancel)
                    .build(k)
                    .key("rename-file-cancel"),
            )
            .child(
                Button::new(t::apply())
                    .variant(ButtonVariant::Submit)
                    .shortcut("↩")
                    .on_press(commit)
                    .build(k)
                    .key("rename-file-apply")
                    .default_button(),
            );

        crate::chrome::dialog("rename-file", t::rename_file_title(), None, k)
            .width(420.0)
            .fit()
            .open(true)
            .on_close(cancel)
            .child(body)
            .child(actions)
            .build(k, layer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_stem_ext_handles_multi_dot_hidden_and_utf8() {
        assert_eq!(split_stem_ext("download.pdf"), ("download", ".pdf"));
        assert_eq!(split_stem_ext("report.2026.pdf"), ("report.2026", ".pdf"));
        assert_eq!(split_stem_ext("SCAN.PDF"), ("SCAN", ".PDF"));
        assert_eq!(split_stem_ext(".hidden"), (".hidden", ""));
        assert_eq!(split_stem_ext(".hidden.pdf"), (".hidden", ".pdf"));
        assert_eq!(split_stem_ext("noext"), ("noext", ""));
        assert_eq!(split_stem_ext("trailing."), ("trailing.", ""));
        let (stem, ext) = split_stem_ext("résumé.2026.pdf");
        assert_eq!((stem, ext), ("résumé.2026", ".pdf"));
        assert_eq!(&"résumé.2026.pdf"[..stem.len()], "résumé.2026");
    }

    #[test]
    fn validate_name_preserves_extension_and_rejects_invalid() {
        assert_eq!(validate_name_for("invoice.pdf", ".pdf", false), Ok("invoice.pdf".into()));
        assert_eq!(validate_name_for("invoice", ".pdf", false), Ok("invoice.pdf".into()));
        assert_eq!(validate_name_for("report.2026", ".pdf", false), Ok("report.2026.pdf".into()));
        assert_eq!(validate_name_for("invoice.PDF", ".pdf", false), Ok("invoice.PDF".into()));
        assert_eq!(validate_name_for("plain", "", false), Ok("plain".into()));

        assert_eq!(validate_name_for("", ".pdf", false), Err(NameError::Empty));
        assert_eq!(validate_name_for("   ", ".pdf", false), Err(NameError::Empty));
        assert_eq!(validate_name_for(".pdf", ".pdf", false), Err(NameError::Empty));
        assert_eq!(validate_name_for("   .pdf", ".pdf", false), Err(NameError::Empty));

        assert!(matches!(validate_name_for("a/b.pdf", ".pdf", false), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("a\\b.pdf", ".pdf", false), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("a\0b.pdf", ".pdf", false), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("invoice\u{202E}gpj.pdf", ".pdf", false), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("\u{200B}.pdf", ".pdf", false), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("a:b.pdf", ".pdf", true), Err(NameError::Characters(_))));
        assert!(matches!(validate_name_for("a?b.pdf", ".pdf", true), Err(NameError::Characters(_))));

        assert!(matches!(validate_name_for(".", ".pdf", false), Err(NameError::Reserved(_))));
        assert!(matches!(validate_name_for("..", ".pdf", false), Err(NameError::Reserved(_))));
        assert!(matches!(validate_name_for("...pdf", ".pdf", false), Err(NameError::Reserved(_))));
        assert!(matches!(validate_name_for("..pdf", ".pdf", false), Err(NameError::Reserved(_))));

        for reserved in ["CON", "prn.pdf", "Aux.2026.pdf", "NUL", "com1.pdf", "COM9.pdf", "lpt1", "LPT9.pdf"] {
            assert!(matches!(validate_name_for(reserved, ".pdf", false), Err(NameError::Reserved(_))), "{reserved}");
            assert!(matches!(validate_name_for(reserved, ".pdf", true), Err(NameError::Reserved(_))), "{reserved}");
        }
        assert_eq!(validate_name_for("console.pdf", ".pdf", true), Ok("console.pdf".into()));
        assert_eq!(validate_name_for("com10.pdf", ".pdf", true), Ok("com10.pdf".into()));

        assert_eq!(validate_name_for("report.pdf ", ".pdf", true), Err(NameError::TrailingDotOrSpace));
        assert_eq!(validate_name_for("report.pdf.", ".pdf", true), Err(NameError::TrailingDotOrSpace));
        assert_eq!(validate_name_for("report.", "", true), Err(NameError::TrailingDotOrSpace));
    }
}