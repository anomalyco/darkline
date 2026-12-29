//! The page commands, each with the scope it acts on, in one table (`ALL`). The selection strip,
//! its ⋯, the thumbnails' menu, a gap's menu and the toolbar's ⋯ build from it, so a command
//! shows only where its scope says, and each runs the function its menu-bar and palette entry
//! runs (`menu.rs`, under the same id).
//!
//! - **Selection:** the pages selected in the sidebar or the grid, else the page in view. The
//!   strip shows the most used (`bar`) and its ⋯ the rest; the thumbnails' menu shows them all.
//! - **Gap:** pages go into a gap between two pages, never over the selection: the gap pointed
//!   at (its line and +, a right-click on it), else after the last selected page, else after the
//!   page in view (`insert_gap`, which the toolbar's ⋯ names: "Insert after page 5").
//! - **Document:** the whole document; the dialog asks which pages, offering the selected ones
//!   when two or more are (`for_dialog`).
//!
//! What doesn't apply to the pages selected is left out, not greyed (`applies`).

use crate::app::App;
use reader_i18n::t;
use rune::{Icon, Tx};
use rune_kit::{Menu, MenuItem};
use rune_theme_opencode::icons as ic;
use std::collections::BTreeSet;

/// What a page command acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Selection,
    Gap,
    Document,
}

#[derive(Clone, Copy)]
enum Run {
    /// On the selection, or the document.
    Now(fn(&mut App, &mut Tx)),
    /// Into a gap: an insertion index.
    At(fn(&mut App, usize, &mut Tx)),
}

pub struct PageCommand {
    /// Its menu entry's id (`menu.rs`), which also names its shortcut.
    pub id: &'static str,
    pub scope: Scope,
    icon: &'static Icon,
    /// Its words for `n` selected pages (Rescan says how many).
    title: fn(u64) -> String,
    /// Its button's words in the selection strip, which shows only these.
    bar: Option<fn() -> &'static str>,
    /// Whether it applies to `n` selected pages of `total`.
    applies: fn(usize, usize) -> bool,
    /// Neighbours in a group sit together; a menu puts a rule between groups.
    group: u8,
    /// Shown in the danger colour, last (DESIGN.md).
    danger: bool,
    run: Run,
}

// Without an explicit selection Delete acts on the focused or current page.
fn can_delete(n: usize, total: usize) -> bool {
    n.max(1) < total
}

fn always(_: usize, _: usize) -> bool {
    true
}

/// The order menus show them in.
pub static ALL: &[PageCommand] = &[
    PageCommand { id: "rotate-right", scope: Scope::Selection, icon: &ic::OUTLINE_ROTATE_CLOCKWISE, title: |_| t::rotate_right().into(), bar: Some(t::rotate), applies: always, group: 0, danger: false, run: Run::Now(|s, _| super::rotate(s, 90)) },
    PageCommand { id: "rotate-left", scope: Scope::Selection, icon: &crate::tools::ROTATE_LEFT, title: |_| t::rotate_left().into(), bar: None, applies: always, group: 0, danger: false, run: Run::Now(|s, _| super::rotate(s, -90)) },
    PageCommand { id: "duplicate-pages", scope: Scope::Selection, icon: &ic::OUTLINE_COPY, title: |_| t::pages_duplicate().into(), bar: None, applies: always, group: 0, danger: false, run: Run::Now(|s, _| super::duplicate(s)) },
    PageCommand { id: "extract", scope: Scope::Selection, icon: &crate::tools::EXTRACT, title: |_| t::pages_extract().into(), bar: Some(t::pages_extract), applies: always, group: 0, danger: false, run: Run::Now(super::extract_dialog) },
    PageCommand { id: "export-images", scope: Scope::Selection, icon: &ic::PHOTO, title: |_| t::page_export_as_images().into(), bar: None, applies: always, group: 0, danger: false, run: Run::Now(|s, _| crate::image_export::open_pages(s)) },
    // Interleaving takes two pages or more.
    PageCommand { id: "interleave", scope: Scope::Selection, icon: &crate::tools::INTERLEAVE, title: |_| t::pages_interleave().into(), bar: None, applies: |n, _| n >= 2, group: 1, danger: false, run: Run::Now(|s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::Interleave)) },
    PageCommand { id: "interleave-reversed", scope: Scope::Selection, icon: &crate::tools::INTERLEAVE, title: |_| t::pages_interleave_reversed().into(), bar: None, applies: |n, _| n >= 2, group: 1, danger: false, run: Run::Now(|s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::BacksReversed)) },
    PageCommand { id: "deinterleave", scope: Scope::Selection, icon: &crate::tools::DEINTERLEAVE, title: |_| t::pages_deinterleave().into(), bar: None, applies: |n, _| n >= 2, group: 1, danger: false, run: Run::Now(|s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::Deinterleave)) },
    PageCommand { id: "reverse-pages", scope: Scope::Selection, icon: &crate::tools::REVERSE, title: |_| t::page_reverse().into(), bar: None, applies: |n, _| n >= 2, group: 1, danger: false, run: Run::Now(|s, _| super::split_merge::reverse_pages(s)) },
    // Shown before any scanner is known, as Insert from scanner is: the scanner side starts only
    // when the scan row first opens (scan/mod.rs), so the launch stays still.
    PageCommand { id: "rescan-pages", scope: Scope::Selection, icon: &ic::REFRESH, title: t::rescan_pages, bar: None, applies: always, group: 2, danger: false, run: Run::Now(crate::scan::rescan) },
    // A document keeps a page.
    PageCommand { id: "delete-pages", scope: Scope::Selection, icon: &ic::TRASH, title: |_| t::pages_delete().into(), bar: Some(t::pages_delete), applies: can_delete, group: 3, danger: true, run: Run::Now(|s, _| super::delete(s)) },
    PageCommand { id: "insert-blank-page", scope: Scope::Gap, icon: &crate::tools::BLANK_PAGE, title: |_| t::insert_blank().into(), bar: None, applies: always, group: 4, danger: false, run: Run::At(|s, at, _| super::insert_blank_at(s, at)) },
    PageCommand { id: "insert", scope: Scope::Gap, icon: &crate::tools::INSERT, title: |_| t::insert_file().into(), bar: None, applies: always, group: 4, danger: false, run: Run::At(super::insert_dialog_at) },
    PageCommand { id: "scan", scope: Scope::Gap, icon: &crate::scan::SCANNER, title: |_| t::insert_scanner().into(), bar: None, applies: always, group: 4, danger: false, run: Run::At(crate::scan::insert_at) },
    PageCommand { id: "split", scope: Scope::Document, icon: &crate::tools::SPLIT_PAGES, title: |_| t::split_pdf().into(), bar: None, applies: always, group: 5, danger: false, run: Run::Now(super::split_merge::open_split) },
    PageCommand { id: "crop", scope: Scope::Document, icon: &super::crop::ICON, title: |_| t::crop().into(), bar: None, applies: always, group: 5, danger: false, run: Run::Now(super::crop::open) },
    PageCommand { id: "stamp", scope: Scope::Document, icon: &crate::tools::STAMP, title: |_| t::stamp().into(), bar: None, applies: always, group: 5, danger: false, run: Run::Now(|s, tx| super::stamps::open(s, super::stamps::Kind::Stamp, tx)) },
    PageCommand { id: "header-footer", scope: Scope::Document, icon: &crate::tools::HEADER_FOOTER, title: |_| t::header_footer().into(), bar: None, applies: always, group: 5, danger: false, run: Run::Now(|s, tx| super::stamps::open(s, super::stamps::Kind::HeaderFooter, tx)) },
    PageCommand { id: "number", scope: Scope::Document, icon: &crate::tools::NUMBER, title: |_| t::number_pages().into(), bar: None, applies: always, group: 5, danger: false, run: Run::Now(|s, tx| super::stamps::open(s, super::stamps::Kind::Number, tx)) },
];

impl PageCommand {
    /// Run it; a gap command goes into `gap`, else where `insert_gap` says.
    pub fn run(&self, s: &mut App, tx: &mut Tx, gap: Option<usize>) {
        match self.run {
            Run::Now(f) => f(s, tx),
            Run::At(f) => {
                let at = gap.unwrap_or_else(|| insert_gap(s));
                f(s, at, tx)
            }
        }
    }

    pub fn applies(&self, s: &App) -> bool {
        // One the build left out (a scanner's, without one): the command registry says.
        if !crate::commands::built(self.id) {
            return false;
        }
        // A read-only document only offers exporting its pages as images.
        if self.id != "export-images" && !crate::commands::has_editable_document(s) {
            return false;
        }
        let total = s.tab().map_or(0, |t| t.view.layout.len());
        (self.applies)(count(s), total)
    }

    pub fn is_bar(&self) -> bool {
        self.bar.is_some()
    }

    /// Its words in the strip.
    pub fn bar_label(&self) -> &'static str {
        self.bar.map_or("", |f| f())
    }

    pub fn icon(&self) -> &'static Icon {
        self.icon
    }

    pub fn danger(&self) -> bool {
        self.danger
    }
}

/// `m` with the commands `pick` takes that apply now, a rule between groups. Picking one calls
/// `close` (its menu's state), then runs it into `gap` (gap commands; none for the default).
pub fn add_to(mut m: Menu, s: &App, pick: impl Fn(&PageCommand) -> bool, gap: Option<usize>, close: fn(&mut App)) -> Menu {
    let n = count(s) as u64;
    let mut last = None;
    for c in ALL.iter().filter(|c| pick(c) && c.applies(s)) {
        if last.is_some_and(|g| g != c.group) {
            m = m.separator();
        }
        last = Some(c.group);
        let item = MenuItem::new((c.title)(n)).key(format!("page-cmd-{}", c.id)).icon(c.icon).danger(c.danger).on_select_tx(move |s: &mut App, tx: &mut Tx| {
            close(s);
            // The pages first, as the toolbar's tools do, when an insert or a page dialog comes
            // from reading mode.
            if c.scope != Scope::Selection {
                crate::reading::leave(s);
            }
            c.run(s, tx, gap);
        });
        m = m.item(item);
    }
    m
}

/// The pages selected where they show (the sidebar or the grid). None while they're hidden: a
/// command never acts on pages the person can't see selected.
pub fn selected(s: &App) -> Option<&BTreeSet<usize>> {
    let tab = s.tab()?;
    (!tab.edit.selected.is_empty() && (super::pages::open(s) || crate::arrange::grid(s))).then_some(&tab.edit.selected)
}

/// Delete has pages to act on and leaves one: not every page selected.
pub fn deletable(s: &App) -> bool {
    s.tab().is_some_and(|t| can_delete(count(s), t.view.layout.len()))
}

/// How many pages are selected where they show.
pub fn count(s: &App) -> usize {
    selected(s).map_or(0, BTreeSet::len)
}

/// A dialog's "Selected pages" choice (Stamp, Number pages, Crop, Page size): two selected or
/// more, not every page. One is most often the page clicked to go there, and every page is All.
pub fn for_dialog(s: &App) -> Option<Vec<usize>> {
    let total = s.tab()?.view.layout.len();
    selected(s).filter(|sel| sel.len() >= 2 && sel.len() < total).map(|sel| sel.iter().copied().collect())
}

/// Where an insert goes when no gap was pointed at: after the last selected page, else after the
/// page in view.
pub fn insert_gap(s: &App) -> usize {
    let Some(tab) = s.tab() else { return 0 };
    selected(s).and_then(|sel| sel.last().copied()).unwrap_or(tab.view.vis.current) + 1
}

/// A gap's menu title: before the first page, between two, or after the last.
pub fn gap_title(s: &App, gap: usize) -> String {
    let total = s.tab().map_or(0, |t| t.view.layout.len());
    match gap {
        0 => t::insert_before_page(1),
        g if g >= total => t::insert_after_page(total),
        g => t::insert_between(g, g + 1),
    }
}
