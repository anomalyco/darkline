//! Rename… (the tab's menu, File, a double-click on the active tab's title): the document's file renamed
//! in its folder, its extension kept, the document left open as it is (unsaved changes included,
//! the next save going to the new name) and everything that knows the file by its path following.

use crate::app::App;
use reader_i18n::t;
use rune::{El, TextEdit, Tx};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, TextInput};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub struct Edit {
    tab: u64,
    name: TextEdit,
    error: Option<String>,
}

/// A document opened from a file: not a Start tab, nor an untitled one (it lives in the cache).
/// The browser renames none (files/memory.rs).
pub fn renamable(s: &App, i: usize) -> bool {
    cfg!(feature = "fs") && s.tabs.get(i).is_some_and(|t| !t.start && !t.edit.untitled && t.doc.is_some())
}

/// `e`, tab `id`'s title: while it's the active tab's, a double-click on it renames, as a sheet's
/// tab does in a spreadsheet; a single click (a habit on the tab in use) does nothing. A drag
/// from it is the tab's, claimed past the slop.
pub fn title(s: &App, e: El, id: u64) -> El {
    if s.settings.open || s.tabs.get(s.active).is_none_or(|t| t.id != id) || !renamable(s, s.active) {
        return e;
    }
    e.focusable(false).preserve_focus_on_press(true).a11y_hidden().on_double_press(|s: &mut App| start(s, s.active))
}

/// The dialog for tab `i`, its file's name without the extension, all of it selected.
pub fn start(s: &mut App, i: usize) {
    if !renamable(s, i) {
        return;
    }
    let stem = s.tabs[i].path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut name = TextEdit::new(stem.clone());
    name.set_selection(0, stem.len());
    s.rename = Some(Edit { tab: s.tabs[i].id, name, error: None });
}

/// Controls, and the bidi and zero-width characters that can make a name read as another (its
/// extension reordered), as the phone apps refuse (Android's `FileNames`).
fn invisible(c: char) -> bool {
    c.is_ascii_control() || matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

fn problem(name: &str) -> Option<String> {
    if matches!(name, "" | "." | "..") {
        return Some(t::mobile_name_empty().into());
    }
    let mut bad = String::new();
    for c in name.chars().filter(|&c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || invisible(c)) {
        let c = if invisible(c) { '␀' } else { c };
        if !bad.contains(c) {
            bad.extend([c, ' ']);
        }
    }
    (!bad.is_empty()).then(|| t::mobile_name_characters(bad.trim_end()))
}

/// Return or Rename: the file renamed, or what went wrong said under the field (the file and the
/// tab as they were). The same name just closes it.
fn commit(s: &mut App) {
    let Some(e) = &s.rename else { return };
    let typed = e.name.text.trim().to_string();
    let Some(i) = s.tabs.iter().position(|t| t.id == e.tab).filter(|&i| renamable(s, i)) else {
        s.rename = None;
        return;
    };
    let old = s.tabs[i].path.clone();
    let new = old.with_file_name(match old.extension() {
        Some(x) => format!("{typed}.{}", x.to_string_lossy()),
        None => typed.clone(),
    });
    let done = match problem(&typed) {
        Some(why) => Err(why),
        None if new == old => Ok(()),
        None => crate::files::rename_file(&old, &new).map(|()| moved(s, &old, &new)).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => t::mobile_name_taken(new.file_name().unwrap_or_default().to_string_lossy()),
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => t::mobile_cant_rename_about().into(),
            _ => e.to_string(),
        }),
    };
    match done {
        Ok(()) => s.rename = None,
        Err(why) => {
            if let Some(e) = s.rename.as_mut() {
                e.error = Some(why);
            }
        }
    }
}

/// Everything that knows the file by `old` knows it by `new`: its tabs (a duplicate too) and their
/// editors, the sandbox's bookmark, the file watcher, the journal, recents and the session.
fn moved(s: &mut App, old: &Path, new: &Path) {
    let title = new.file_name().unwrap_or_default().to_string_lossy().into_owned();
    crate::files::remember_scope(new);
    for tab in s.tabs.iter_mut().filter(|t| t.path == old) {
        if let Some(ed) = tab.edit.editor.as_mut()
            && ed.doc.source(0).path.as_deref() == Some(old)
        {
            ed.doc.moved(new);
        }
        tab.path = new.to_path_buf();
        tab.title = title.clone();
        tab._scope = crate::files::acquire_scope(new);
        // The old name's watch goes with its inbox: the rename isn't the file going away.
        #[cfg(feature = "fs")]
        s.watcher.follow(tab, crate::files::watch::Stamp::read(new));
    }
    crate::files::forget_scope(old);
    let renamed = |p: &mut PathBuf| {
        if p == old {
            *p = new.to_path_buf();
        }
    };
    s.recent.iter_mut().for_each(renamed);
    s.reading_docs.iter_mut().for_each(renamed);
    s.deferred.iter_mut().for_each(|(_, p)| renamed(p));
    s.folds.iter_mut().for_each(|f| renamed(&mut f.path));
    if let Some(m) = s.recents.meta.remove(old) {
        s.recents.meta.insert(new.to_path_buf(), m);
    }
    crate::recovery::moved(s, old, new);
    s.mark_tabs_changed();
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(edit) = &s.rename else { return };
    let input = TextInput::new(&edit.name)
        .label(t::mobile_file_name())
        .width(None)
        .autofocus()
        .invalid(edit.error.is_some())
        .on_edit_opt(|s: &mut App| s.rename.as_mut().map(|e| &mut e.name))
        .on_change(|s: &mut App, _: &mut Tx| {
            if let Some(e) = s.rename.as_mut() {
                e.error = None;
            }
        })
        .on_submit(|s: &mut App, _: &mut Tx| commit(s));
    let mut field = rune::col().w_full().px(16.0).pb(4.0).gap(6.0).child(input.build(k).key("rename-file-name").w_full());
    if let Some(why) = &edit.error {
        field = field.child(crate::chrome::inline_error("rename-file-error", why.clone(), k).w_full());
    }
    let actions = rune::row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .justify_end()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(|s: &mut App| s.rename = None).build(k).key("rename-file-cancel"))
        .child(
            Button::new(t::mobile_rename_title())
                .variant(ButtonVariant::Submit)
                .shortcut("↩")
                .on_press(commit)
                .build(k)
                .key("rename-file-rename")
                .default_button(),
        );
    Dialog::new("rename-file", t::mobile_rename_title())
        .close_button(false)
        .width(420.0)
        .fit()
        .open(true)
        .on_close(|s: &mut App| s.rename = None)
        .child(field)
        .child(actions)
        .build(k, layer);
}
