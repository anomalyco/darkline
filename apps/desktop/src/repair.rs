//! A damaged file, read repaired: a quiet notice under the top bar, as the phones' banner, with
//! Save Repaired Copy…, the same as File ▸ Save Repaired Copy…. The document isn't dirty for it
//! (closing never asks), and any save of it is a full rewrite.

use crate::app::App;
use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use reader_i18n::t;
use rune_theme_opencode::icons as ic;
use std::path::{Path, PathBuf};

/// A tab whose file needed repairing to be read.
#[derive(Clone, Debug, Default)]
pub struct Damaged {
    /// The notice was closed (the menu item stays).
    pub dismissed: bool,
    /// Why the last Save Repaired Copy failed, in an error pill until it's closed or a copy saves.
    pub error: Option<String>,
}

/// Note whether the tab's document needed repairing: at open, and again once its first page is
/// shown (some repairs are only found reading a page). Asks what the engine already noted, so a
/// sound file costs nothing.
pub fn check(tab: &mut crate::tab::Tab) {
    let Some(doc) = &tab.doc else { return };
    if !doc.is_pdf() {
        return;
    }
    if tab.damaged.is_none() && !doc.repairs().is_empty() {
        tab.damaged = Some(Damaged::default());
    }
}

/// Whether the active tab's file was repaired (File ▸ Save Repaired Copy… is enabled).
pub fn is_repaired(s: &App) -> bool {
    s.tab().is_some_and(|t| t.doc.is_some() && t.damaged.is_some())
}

/// The notice, neutral (it isn't an error) under the top bar: the words, Save Repaired Copy… and
/// close.
pub fn notice(s: &App, k: &Kit) -> Option<El> {
    s.tab()?.damaged.as_ref().filter(|d| !d.dismissed)?;
    let c = &k.c;
    let ck = crate::chrome::capsule_kit(k.dark);
    let words = t::repaired_notice(crate::brand::NAME);
    // The words wrap and the pill shrinks to the window (a long language in a narrow one ran off
    // both sides, its close button with it); its buttons keep their size. In a narrow window the
    // buttons move under the words, so the words keep a readable measure instead of one word a
    // line beside them.
    let save = Button::new(t::save_repaired_copy()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(save_copy_dialog).build(ck).key("repair-save");
    let close = IconButton::new(&ic::XMARK_SMALL)
        .variant(IconButtonVariant::GhostMuted)
        .help(t::close())
        .on_press(|s: &mut App| {
            if let Some(d) = s.tab_mut().and_then(|t| t.damaged.as_mut()) {
                d.dismissed = true;
            }
        })
        .build(ck)
        .key("repair-close");
    let words = text(words).font(k.ty.small_medium).color(c.text_muted).wrap();
    let p = if s.viewport[0] > 0.0 && s.viewport[0] < 520.0 {
        col()
            .key("repair-notice")
            .min_h(28.0)
            .w_full()
            .max_w(360.0)
            .py(6.0)
            .px(12.0)
            .gap(6.0)
            .radius(14.0)
            .shrink()
            .min_w(0.0)
            .fill(c.bg_base)
            .child(words.w_full().shrink().min_w(0.0))
            .child(row().w_full().gap(6.0).center_y().justify_end().child(save).child(close))
    } else {
        row()
            .key("repair-notice")
            .min_h(28.0)
            .py(2.0)
            .pl(12.0)
            .pr(4.0)
            .gap(6.0)
            .radius(14.0)
            .center()
            .shrink()
            .min_w(0.0)
            .fill(c.bg_base)
            .child(words.shrink().min_w(0.0))
            .child(save)
            .child(close)
    };
    Some(crate::chrome::top_notice(s, p, k))
}

/// A Save Repaired Copy that failed: an error pill with Save repaired copy… to try again.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let e = s.tab()?.damaged.as_ref()?.error.clone()?;
    let fix = crate::chrome::fix("repair-error-fix", t::save_repaired_copy(), save_copy_dialog, k);
    let close = |s: &mut App| {
        if let Some(d) = s.tab_mut().and_then(|t| t.damaged.as_mut()) {
            d.error = None;
        }
    };
    Some(crate::chrome::error_pill(crate::chrome::Failed { key: "repair-error", title: e, about: None, fix: Some(fix), details: None, close }, k))
}

/// File ▸ Save Repaired Copy…: where to, then `save_copy`.
pub fn save_copy_dialog(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab().filter(|t| t.doc.is_some() && t.damaged.is_some()) else { return };
    let id = tab.id;
    let stem = tab.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tab.title.clone());
    let options = rune::FileDialogOptions { title: t::save_repaired_copy_title().into(), file_name: Some(t::repaired_copy_name(&stem)), directory: tab.path.parent().map(Path::to_path_buf), ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| {
        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
            save_copy(s, i, crate::files::path_of(&target));
        }
    });
}

/// Write tab `i`'s document, as read repaired (its edits too), to `path`: a full rewrite,
/// checked to hold every page the repaired reading shows before it replaces anything. The tab
/// then shows the copy, which reads without repairs, as Save As shows the file saved.
pub fn save_copy(s: &mut App, i: usize, path: PathBuf) -> bool {
    if !crate::commands::has_editable_document(s) || !s.tabs.get(i).and_then(|t| t.doc.as_ref()).is_some_and(|d| d.is_editable()) {
        return false;
    }
    let Some(tab) = s.tabs.get(i) else { return false };
    let in_place = path == tab.path;
    if i == s.active {
        crate::edit::commit_typing(s);
    }
    let active = s.active;
    s.active = i;
    let ok = crate::edit::editor(s).is_some();
    s.active = active;
    let res = match s.tabs[i].edit.editor.as_ref().filter(|_| ok) {
        Some(ed) => crate::files::write_repaired(&ed.doc, &path, in_place).map_err(|e| t::cant_save(path.display(), e)),
        None => Err(s.edit.error.clone().unwrap_or_default()),
    };
    match res {
        Ok(_) => {
            crate::recovery::saved(s, i);
            crate::edit::reopen(s, i, path);
            true
        }
        Err(e) => {
            reader_log::error!("can't save a repaired copy to {}: {e}", path.display());
            if let Some(d) = s.tabs[i].damaged.as_mut() {
                d.error = Some(e);
            }
            false
        }
    }
}
