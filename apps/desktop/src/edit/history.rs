//! Edit history: the sidebar on the right that lists the document's edits, the newest first, over
//! the document as it was opened. A press goes back to that step, or forward to one undone, as
//! that many Undos or Redos would.

use super::{Editor, Right};
use crate::app::App;
use reader_i18n::t;
use reader_ops::edit::{Op, annots::Shape};
use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Kit, ScrollBar};

/// One undo step: how many operations are applied once it is, what it did and to which page.
struct Step {
    end: usize,
    label: &'static str,
    page: Option<usize>,
}

/// Edit history is open: the toolbar's button, View ▸ Edit history, ⌥⌘6. The keys go to its list.
pub fn toggle(s: &mut App, tx: &mut Tx) {
    super::toggle_right(s, Right::History);
    if super::right_shown(s) == Some(Right::History) {
        tx.focus_when_shown(key(at(s)), false);
    }
}

fn editor(s: &App) -> Option<&Editor> {
    s.tab()?.edit.editor.as_ref()
}

fn at(s: &App) -> usize {
    editor(s).map_or(0, |ed| ed.doc.history().len())
}

fn key(end: usize) -> String {
    format!("history-{end}")
}

/// The steps made and those undone, the oldest first.
fn steps(ed: &Editor) -> Vec<Step> {
    let ops: Vec<&Op> = ed.doc.history().iter().chain(ed.doc.redoable()).collect();
    // How many pages there were before each operation, which tells what a new page list did;
    // unknown past one whose outcome only applying it tells.
    let mut pages = Some(ed.base.page_count());
    let (mut out, mut i) = (Vec::new(), 0);
    while i < ops.len() {
        let end = ed.groups.iter().find(|g| g.start == i).map_or(i + 1, |g| g.end.min(ops.len()));
        let (label, page) = describe(ops[i], pages);
        for op in &ops[i..end] {
            pages = match op {
                Op::SetPages { picks, .. } => Some(picks.len()),
                Op::InsertBlank { count, .. } => pages.map(|n| n + count),
                Op::InsertImages { images, .. } => pages.map(|n| n + images.len()),
                Op::InsertScans { pages: new, .. } => pages.map(|n| n + new.len()),
                Op::Impose { .. } | Op::Group(_) => None,
                _ => pages,
            };
        }
        out.push(Step { end, label, page });
        i = end;
    }
    out
}

/// What an operation did, in the words its own command has where there are some, and the page it
/// was on when it's on one.
fn describe(op: &Op, pages: Option<usize>) -> (&'static str, Option<usize>) {
    let one = |p: &[usize]| if let [p] = p { Some(*p) } else { None };
    match op {
        Op::Rotate { pages, .. } => (t::rotate(), one(pages)),
        Op::Crop { boxes } => (t::crop_button(), if let [(p, _)] = &boxes[..] { Some(*p) } else { None }),
        Op::Uncrop { pages } => (t::crop_button(), one(pages)),
        Op::Resize { pages, .. } => (t::page_size_title(), one(pages)),
        Op::ExpandPages { pages, .. } => (t::margin_btn(), one(pages)),
        Op::InsertBlank { at, .. } => (t::insert_blank_page(), Some(*at)),
        Op::InsertImages { .. } | Op::InsertScans { .. } => (t::history_insert_pages(), None),
        Op::SetPages { picks, .. } => match pages.map(|n| picks.len().cmp(&n)) {
            Some(std::cmp::Ordering::Less) => (t::delete_pages(), None),
            Some(std::cmp::Ordering::Greater) => (t::history_insert_pages(), None),
            Some(std::cmp::Ordering::Equal) => (t::history_reorder_pages(), None),
            None => (t::pages(), None),
        },
        Op::Impose { .. } => (t::impose_title(), None),
        Op::AddMarkup { page, markup, .. } => (shape(&markup.shape), Some(*page)),
        Op::EditMarkup { page, .. } | Op::TurnStamp { page, .. } | Op::StampOpacity { page, .. } => (t::history_edit_markup(), Some(*page)),
        Op::SetAnnotRect { page, .. } | Op::MoveImage { page, .. } | Op::MovePageImage { page, .. } => (t::history_move(), Some(*page)),
        Op::DeleteAnnots { items } => (t::history_delete_markup(), items.first().map(|i| i.0)),
        Op::Draw { page, .. } => (t::draw(), Some(*page)),
        Op::AddText { page, .. } => (t::markup_text_box(), Some(*page)),
        Op::EditText { page, .. } | Op::EditBlock { page, .. } | Op::CloseUp { page, .. } => (t::markup_edit_text(), Some(*page)),
        Op::AddSignature { page, .. } => (t::sign_help(), Some(*page)),
        Op::AddStamp { page, .. } => (t::stamps(), Some(*page)),
        Op::RepeatStamp { .. } => (t::stamps(), None),
        Op::AddImage { page, .. } | Op::PlacePdfPage { page, .. } | Op::PlaceSvg { page, .. } => (t::add_image_title(), Some(*page)),
        Op::RemoveImage { page, .. } | Op::RemovePageImage { page, .. } => (t::history_delete_image(), Some(*page)),
        Op::Redact { .. } => (t::markup_redact(), None),
        Op::AddTextLayer { page, .. } => (t::scan_recognize(), Some(*page)),
        Op::SetFields { .. } | Op::UpdateForm { .. } => (t::enc_perm_fill(), None),
        Op::FlattenForm { .. } | Op::Flatten { annotations: false, .. } => (t::flatten_btn_forms(), None),
        Op::Flatten { forms: false, .. } => (t::flatten_btn_markup(), None),
        Op::Flatten { .. } => (t::flatten_btn_both(), None),
        Op::Stamp { .. } => (t::stamp_title(), None),
        Op::HeaderFooter { .. } => (t::hf_title(), None),
        Op::RemoveWatermarks { .. } => (t::wm_title(), None),
        Op::Greyscale { .. } => (t::grey_title(), None),
        Op::SetOutline { .. } => (t::outline(), None),
        Op::SetMetadata { .. } => (t::properties_title(), None),
        Op::AddAttachment { .. } | Op::RemoveAttachment { .. } => (t::props_tab_attachments(), None),
        Op::Group(ops) if !ops.is_empty() => describe(&ops[0], None),
        // What only agents and scripts do.
        _ => (t::history_other(), None),
    }
}

fn shape(s: &Shape) -> &'static str {
    match s {
        Shape::Highlight(_) => t::markup_highlight(),
        Shape::Underline(_) | Shape::Squiggly(_) => t::markup_underline(),
        Shape::StrikeOut(_) => t::markup_strike_through(),
        Shape::Note(_) | Shape::Caret(_) => t::markup_note(),
        Shape::Square(_) => t::markup_rectangle(),
        Shape::Circle(_) => t::markup_ellipse(),
        Shape::Arrow(..) => t::markup_arrow(),
        Shape::Line { .. } => t::markup_line(),
        Shape::FreeText { .. } => t::markup_text_box(),
        Shape::Ink(_) | Shape::PressureInk(_) | Shape::Polygon(_) | Shape::PolyLine(_) => t::draw(),
    }
}

/// A step's row; the one the document is at is selected, and those undone are fainter.
fn row_el(step: &Step, at: usize, k: &Kit) -> El {
    let c = &k.c;
    let end = step.end;
    let ink = if end > at { c.text_faint } else { c.text_base };
    let r = row()
        .key(key(end))
        .role("option")
        .label(step.label)
        .w_full()
        .px(8.0)
        .py(7.0)
        .gap(6.0)
        .center_y()
        .radius(k.radius.md)
        .focusable(true)
        .focus_selected(end == at)
        .child(text(step.label).font(k.ty.ui).color(ink).truncate().shrink())
        .child(el().grow(1.0))
        .children(step.page.map(|p| text(t::page_n(p as u64 + 1)).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_faint)));
    let r = k.interactive(r).on_press(move |s: &mut App| super::travel(s, |_| end));
    if end == at { r.fill(c.pressed) } else { r }
}

pub fn sidebar(s: &App, k: &Kit) -> Option<El> {
    if super::right_shown(s) != Some(Right::History) {
        return None;
    }
    let (steps, at) = (editor(s).map(steps).unwrap_or_default(), at(s));
    let original = Step { end: 0, label: t::edit_history_original(), page: None };
    let list = col().key("history-list").role("listbox").label(t::edit_history()).focus_group().w_full().grow(1.0).min_h(0.0).px(8.0).pb(8.0).scroll(ScrollSpec::default());
    let list = list.children(steps.iter().rev().chain([&original]).map(|step| row_el(step, at, k)));
    Some(super::right_column("edit-history", t::edit_history(), steps.len(), toggle, k).child(list.scroll_bar(k)))
}
