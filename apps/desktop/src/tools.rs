//! The toolbar's tool group, between the page number and the layout: the tools as labelled
//! buttons with optional split menus, the ⋯ menu after Find (Insert after page n, Pages, Add, Document, then Customize toolbar…,
//! Settings… and All commands…; first in it All tools…, toolbox.rs), and customising the group: Customize toolbar… (⋯, View, a right-click on the
//! toolbar) shows a grid of every tool to drag into the group, out of it or along it, or click to
//! add, with Reset to default. Only the group changes; the ends stay. Each tool is a command with a tool id in the
//! one table (`menu.rs`), so the group runs what the menus and the palette do and adds no logic.
//! A narrow toolbar folds its last tool into ⋯, then drops the labels, then folds more tools from
//! the end.

use reader_i18n::t;
use crate::app::App;
use crate::edit::markup::{self, Tool};
use crate::commands::{self, Command};
use crate::plugins::{self, Hook};
use reader_core::PagePreset;
use rune::{Color, Drag, El, Icon, Live, Phase, PointerPress, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, IconButton, IconButtonVariant, Kit, Menu, MenuEntry, MenuItem, Placement, ScrollBar};
use rune_theme_opencode::icons as ic;

/// The group by default: the most-used marks, changing the page's own text beside adding a text
/// box (with only Add text in view, people took it for the way to change text and found none),
/// then signing.
pub const DEFAULT: &[&str] = &["highlight", "underline", "strike-through", "note", "draw", "edit-text", "text-box", "sign", "stamps"];

/// The theme has the clockwise turn only; this is its mirror.
pub static ROTATE_LEFT: Icon = Icon { name: "rotate-counterclockwise", view: 16.0, body: r#"<g transform="matrix(-1 0 0 1 16 0)"><path d="M14.1992 8C14.1992 9.18669 13.8473 10.3467 13.188 11.3334C12.5288 12.3201 11.5917 13.0892 10.4953 13.5433C9.39897 13.9974 8.19257 14.1162 7.02868 13.8847C5.86479 13.6532 4.7957 13.0818 3.95658 12.2426C3.11747 11.4035 2.54602 10.3344 2.31451 9.17054C2.083 8.00666 2.20182 6.80026 2.65594 5.7039C3.11007 4.60754 3.87911 3.67047 4.8658 3.01118C5.85249 2.35189 7.01253 2 8.19922 2C9.87922 2 11.4859 2.66667 12.6926 3.82667L14.1992 5.33333M10.866 5.33333L14.1992 5.33333L14.1993 2" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/></g>"# };

// The theme lacks these; drawn in its 16 pt stroke style. Each says what it does: a stamp for
// Stamp (not a "T"), "#" for page numbers (not a list), a page with an arrow out for Extract (not
// a share box), arrows pressing in for Reduce (not a collapse chevron), a page with a plus for
// Insert (not a folder).
/// A scanner, lid open (the theme has none).
pub static SCANNER: Icon = Icon {
    name: "scanner",
    view: 16.0,
    body: r#"<rect x="1.5" y="8.5" width="13" height="5" rx="1.2" fill="none" stroke="currentColor"/><path d="M2.5 8.5L12.5 3.5" fill="none" stroke="currentColor" stroke-linecap="round"/><path d="M4 11H8" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};
pub static PRINTER: Icon = Icon { name: "printer", view: 16.0, body: r#"<path d="M4.5 6V2.5H11.5V6M4.5 11.5H2.5V6H13.5V11.5H11.5M4.5 9.5H11.5V13.5H4.5V9.5Z" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static STAMP: Icon = Icon { name: "stamp", view: 16.0, body: r#"<path d="M6.5 8.5V6.8C6.5 6 5.5 5.5 5.5 4C5.5 2.9 6.6 2 8 2C9.4 2 10.5 2.9 10.5 4C10.5 5.5 9.5 6 9.5 6.8V8.5M2.5 11.5V10C2.5 9.2 3.2 8.5 4 8.5H12C12.8 8.5 13.5 9.2 13.5 10V11.5H2.5ZM3.5 13.5H12.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static NUMBER: Icon = Icon { name: "page-numbers", view: 16.0, body: r#"<path d="M2.5 6H13.5M2.5 10H13.5M6.5 2.5L5.5 13.5M10.5 2.5L9.5 13.5" fill="none" stroke="currentColor" stroke-linecap="square"/>"# };
pub static EXTRACT: Icon = Icon { name: "extract-pages", view: 16.0, body: r#"<path d="M8 13.5H3.5V2.5H9L11.5 5V7.5M8.5 2.5V5.5H11.5M9.5 11H14M12 9L14 11L12 13" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static REDUCE: Icon = Icon { name: "reduce", view: 16.0, body: r#"<path d="M2.5 2.5L6 6M6 3V6H3M13.5 2.5L10 6M10 3V6H13M2.5 13.5L6 10M6 13V10H3M13.5 13.5L10 10M10 13V10H13" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
// The page menu's: a blank page (Insert's page without its plus), two runs of pages merging into
// one for Interleave and one splitting into two for Deinterleave.
pub static BLANK_PAGE: Icon = Icon { name: "blank-page", view: 16.0, body: r#"<path d="M9 2.5H3.5V13.5H12.5V6L9 2.5ZM8.5 2.5V6.5H12.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static INTERLEAVE: Icon = Icon { name: "interleave", view: 16.0, body: r#"<path d="M3.5 2.5V6L8 9.5L12.5 6V2.5M8 9.5V13.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static DEINTERLEAVE: Icon = Icon { name: "deinterleave", view: 16.0, body: r#"<path d="M8 2.5V6.5M8 6.5L3.5 10V13.5M8 6.5L12.5 10V13.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static INSERT: Icon = Icon { name: "insert-pages", view: 16.0, body: r#"<path d="M9 2.5H3.5V13.5H12.5V6L9 2.5ZM8.5 2.5V6.5H12.5M8 8V12M6 10H10" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static SPLIT_PAGES: Icon = Icon { name: "split-pages", view: 16.0, body: r#"<path d="M6.5 2.5H2.5V13.5H6.5M9.5 2.5H13.5V13.5H9.5M8 1.5V4M8 6.5V9.5M8 12V14.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static REVERSE: Icon = Icon { name: "reverse", view: 16.0, body: r#"<path d="M4.5 2.5V13M2 10.5L4.5 13L7 10.5M11.5 13.5V3M9 5.5L11.5 3L14 5.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static FLATTEN: Icon = Icon { name: "flatten", view: 16.0, body: r#"<path d="M2.5 2.5H13.5V4.5H2.5V2.5ZM4 6.5H12V8.5H4V6.5ZM8 9.5V13.5M6 11.5L8 13.5L10 11.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static SNAPSHOT: Icon = Icon { name: "snapshot", view: 16.0, body: r#"<path d="M2.5 5.5V2.5H5.5M10.5 2.5H13.5V5.5M13.5 10.5V13.5H10.5M5.5 13.5H2.5V10.5M7 2.5H9M7 13.5H9M2.5 7V9M13.5 7V9" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
pub static PAPERCLIP: Icon = Icon { name: "paperclip", view: 16.0, body: r#"<path d="M11.5 4V10.5A3.5 3.5 0 0 1 4.5 10.5V3.5A2.5 2.5 0 0 1 9.5 3.5V10A1.5 1.5 0 0 1 6.5 10V4.5" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"# };
/// An open padlock, for "Not protected" on the Security tab (the theme has only the closed one).
pub static LOCK_OPEN: Icon = Icon { name: "lock-open", view: 16.0, body: r#"<path d="M3.5 7.5H12.5V13.5H3.5V7.5ZM8 10V11M5.5 7.5V4.5C5.5 3.4 6.4 2.5 7.5 2.5C8.6 2.5 9.5 3.4 9.5 4.5V5.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
/// A page with rules at its head and foot, for Header and footer.
pub static HEADER_FOOTER: Icon = Icon { name: "header-footer", view: 16.0, body: r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM5.5 5H10.5M5.5 11H10.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
/// A figure in a circle, for Check standards and accessibility.
pub static ACCESSIBILITY: Icon = Icon {
    name: "accessibility",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" fill="none" stroke="currentColor"/><circle cx="8" cy="5" r="1.1" fill="none" stroke="currentColor"/><path d="M5 7.5H11M8 6.1V9.5M8 9.5L6.2 12.2M8 9.5L9.8 12.2" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"#,
};

/// Whether the settings file asks for large toolbar icons (`[toolbar] large-icons = true`).
pub fn large_icons_configured() -> bool {
    crate::config::switch("toolbar.large-icons") == Some(true)
}

/// The toolbar as the settings file has it (`[toolbar]`): its own tools, their words, and icon size.
pub fn load(s: &mut App) {
    s.tool_ids = crate::config::list("toolbar.tools");
    s.hide_labels = crate::config::switch("toolbar.labels") == Some(false);
    s.large_icons = large_icons_configured();
}

/// The toolbar into the settings file: only what differs from the default.
fn keep(s: &App) {
    crate::config::set("toolbar.tools", s.tool_ids.as_ref().map(|v| crate::config::array(v.iter().map(String::as_str))));
    crate::config::set("toolbar.labels", s.hide_labels.then_some(false));
    crate::config::set("toolbar.large-icons", s.large_icons.then_some(true));
}

/// The group's tools in order: the user's list or the default, ids no entry has skipped.
fn items(s: &App) -> Vec<&'static Command> {
    let own = s.tool_ids.as_ref().map(|v| v.iter().map(String::as_str).collect::<Vec<_>>());
    own.unwrap_or_else(|| DEFAULT.to_vec()).into_iter().filter_map(commands::tool).collect()
}

/// The group's tools as the live toolbar shows them: on a read-only document, tools that do not
/// apply to the document's format (such as PDF edit tools) are left out, while applicable tools
/// that are temporarily disabled (such as Back and Forward with empty jump history) stay mounted
/// in place so the group never shifts horizontally. The customizer keeps the full list (`items`)
/// so saving never drops them.
fn visible_items(s: &App) -> Vec<&'static Command> {
    let read_only = s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| !d.is_editable());
    items(s).into_iter().filter(|c| !read_only || c.applies_to_document(s)).collect()
}

fn icon_metrics(k: &Kit) -> rune_kit::IconButtonMetrics {
    k.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(k)).get(ControlSize::Large)
}

fn btn_metrics(k: &Kit) -> rune_kit::ButtonMetrics {
    k.metrics.button.unwrap_or_else(|| rune_kit::ButtonMetrics::kit(k)).get(ControlSize::Large)
}

/// A toolbar icon button's side in `k` (28 pt, or the large icons' 44).
pub fn icon_side(k: &Kit) -> f32 {
    icon_metrics(k).size
}

fn icon_step(k: &Kit) -> f32 {
    icon_side(k) + 2.0
}

const TOOL_GAP: f32 = 4.0;
const TOOL_PAD: f32 = 6.0;
const SEAM_PAD: f32 = 4.0;

#[derive(Clone, Copy)]
enum Split {
    Mark(Tool),
    Draw,
    TextBox,
    Sign,
    Stamp,
}

fn split(id: &str) -> Option<Split> {
    Some(match id {
        "highlight" => Split::Mark(Tool::Highlight),
        "underline" => Split::Mark(Tool::Underline),
        "strike-through" => Split::Mark(Tool::StrikeOut),
        "draw" => Split::Draw,
        "text-box" => Split::TextBox,
        "sign" => Split::Sign,
        "stamps" => Split::Stamp,
        _ => return None,
    })
}

const ARROW_W: f32 = 20.0;

/// Give the page and zoom numbers the same inset as the icons beside them. The full text
/// button inset would push Draw out of a 900 pt window with Large icons.
pub const NUMBER_PAD: f32 = 6.0;

/// The pair takes exactly the two targets' widths. Only the gaps *between* tools cost extra.
fn tool_w(k: &Kit, e: &Command, labels: bool) -> f32 {
    let pair = split(e.id()).is_some();
    let main = if labels {
        let end = if pair { SEAM_PAD } else { TOOL_PAD };
        button_content_w(k, label(e)) + TOOL_PAD + end
    } else if pair {
        // The arrow's 20 pt keeps the pair's icon width unchanged (44/28 before) and leaves
        // room for its 4 pt outer hit slop.
        icon_side(k) - 4.0
    } else {
        icon_side(k)
    };
    main + if pair { ARROW_W } else { 0.0 }
}

/// A large ghost button's width with these words (rune-kit's `Button`): the words in the
/// interface's type, its padding, and its icon and the gap after it.
fn button_w(k: &Kit, words: &str) -> f32 {
    button_content_w(k, words) + 2.0 * btn_metrics(k).padding_x
}

fn button_content_w(k: &Kit, words: &str) -> f32 {
    rune::text::measure(words, &[], k.ty.ui, None).0 + btn_metrics(k).icon + 6.0
}

/// The toolbar's ends with the group's words or without. The left holds the sidebar, page,
/// signatures, Read, Undo and Redo. The right holds page layout, zoom, Find, Notes and ⋯.
fn ends(s: &App, k: &Kit, labels: bool) -> (f32, f32) {
    let zoom = s.tab().map_or(1.0, |t| t.view.user_zoom());
    ends_as(s, k, labels, crate::chrome::narrow_frame(s), zoom)
}

/// The width the toolbar needs for zoom − and +, Reading mode's button and Notes: both ends whole
/// (the group's tools go into ⋯ first) plus the minimum 8 pt gaps around the tool group
/// (`chrome::toolbar`). At 100%, so zooming doesn't move the line.
pub fn wide_w(s: &App, k: &Kit) -> f32 {
    let (lead, trail) = ends_as(s, k, false, false, 1.0);
    16.0 + lead + trail
}

fn ends_as(s: &App, k: &Kit, labels: bool, narrow: bool, zoom: f32) -> (f32, f32) {
    let n = s.tab().map_or(1, |t| t.view.layout.len());
    let step = icon_step(k);
    let reflowable = s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.capabilities().is_reflowable());
    let read = if reflowable {
        0.0
    } else {
        match (narrow, labels) {
            (true, _) => 0.0,
            (false, true) => button_w(k, t::reading_read()) + 2.0,
            (false, false) => step,
        }
    };
    let signatures = if cfg!(feature = "fs") && s.tab().is_some_and(|t| t.edit.signed) { step } else { 0.0 };
    // Undo and Redo, outside Reading mode: they live in the left flex spacer, and reserving their
    // width in `fit` ensures the first edit doesn't change which tools fit (`chrome::toolbar`).
    let history = if s.tab().is_some_and(|t| t.reading.on) { 0.0 } else { 2.0 * step };
    let number = |words: &str| rune::text::measure(words, &[], k.ty.ui.features(crate::chrome::TNUM), None).0 + 2.0 * NUMBER_PAD;
    let lead = 6.0 + step + number(&format!("{n} / {n}")) + 2.0 + signatures + read + history;
    // Page layout, Find and ⋯, with zoom out and in and Notes when there's room; the zoom between.
    let notes = match crate::edit::notes::count(s) {
        _ if narrow => 0.0,
        0 => step,
        c => button_w(k, &c.to_string()) + 2.0,
    };
    // Width beside Page Layout while drawing (`markup::width_button`); the Aa book button sits
    // where Reading mode's button is for other documents.
    let buttons = if narrow { 3.0 } else { 5.0 } + if reflowable { 1.0 } else { 0.0 } + if s.edit.mk.tool.draws() { 1.0 } else { 0.0 };
    let pct = t::zoom_percent(format_args!("{:.0}", zoom * 100.0));
    let trail = buttons * step + number(&pct).max(56.0) + notes + 6.0;
    (lead, trail)
}

fn label(e: &Command) -> &'static str {
    e.title().trim_end_matches('…').trim_end()
}

/// How the group fits the toolbar now: with words or not, and how many tools before the rest
/// go into ⋯.
fn fit(s: &App, k: &Kit, tools: &[&'static Command]) -> (bool, usize) {
    // Before the first layout the width isn't known: everything, until it is.
    if s.canvas[0] <= 0.0 {
        return (!s.hide_labels, tools.len());
    }
    let room = |labels: bool| {
        let (lead, trail) = ends(s, k, labels);
        // A labelled group needs equal room in the two spacers when Undo and Redo appear.
        // In icon mode the group can use the trailing slack to keep more actions in reach.
        let balance = if labels && !s.tab().is_some_and(|t| t.reading.on) {
            if s.edit.mk.tool.draws() { icon_step(k) } else { 2.0 * icon_step(k) }
        } else {
            0.0
        };
        // The lead already includes a 2 pt step after its last item. With history reserved
        // allow 4 pt for the rest of its inset and 8 pt for the trailing spacer.
        s.canvas[0] - lead - trail - balance - if labels { 16.0 } else { 12.0 }
    };
    let fitting = |labels| {
        let room = room(labels);
        let mut used = 0.0;
        tools.iter().take_while(|e| {
            used += tool_w(k, e, labels);
            let fits = used <= room;
            used += TOOL_GAP;
            fits
        }).count()
    };
    if !s.hide_labels {
        // Keep the words that distinguish Edit from Add text if at most the last tool folds.
        let n = fitting(true);
        if n + 1 >= tools.len() {
            return (true, n);
        }
    }
    (false, fitting(false))
}

/// A row tile's width while customising: its icon square without words, else its labelled button.
fn edit_tile_w(k: &Kit, id: &str, labels: bool) -> f32 {
    if !labels {
        return icon_side(k);
    }
    crate::commands::tool(id).map_or_else(|| icon_side(k), |e| button_w(k, label(e)).ceil())
}

fn edit_row_w(k: &Kit, ids: &[&str], labels: bool) -> f32 {
    if ids.is_empty() {
        return 0.0;
    }
    ids.iter().map(|id| edit_tile_w(k, id, labels)).sum::<f32>() + (ids.len().saturating_sub(1)) as f32 * ROW_GAP
}

/// Whether the customised row shows labels now. It follows the toolbar's own fit (so Read and the
/// row agree) and never lets the row overflow the toolbar's ends.
fn edit_labels(s: &App, k: &Kit) -> bool {
    if s.hide_labels {
        return false;
    }
    if s.canvas[0] <= 0.0 {
        return true;
    }
    let tools = items(s);
    if !fit(s, k, &tools).0 {
        return false;
    }
    let (lead, trail) = ends(s, k, true);
    let room = s.canvas[0] - lead - trail - 16.0;
    let ids: Vec<&'static str> = tools.iter().filter_map(|e| e.tool.map(|(id, _)| id)).collect();
    // Counting an in-flight grid drag up front keeps the row from overflowing `room` or shifting its
    // center when a wide tool hovers over it.
    let incoming = s.custom.drag.as_ref().filter(|d| d.started && d.from.is_none()).map(|d| d.id);
    let row_w = edit_row_w(k, &ids, true);
    let need = match incoming {
        Some(id) => {
            if ids.is_empty() {
                edit_tile_w(k, id, true)
            } else {
                row_w + ROW_GAP + edit_tile_w(k, id, true)
            }
        }
        None => row_w,
    };
    // The customiser frame adds 2 pt padding and 1 pt border on each side.
    need.max(icon_side(k)) + 6.0 <= room
}

/// Whether the toolbar's buttons show their words now: Reading mode's follows the group's,
/// in reading mode too (where the group isn't shown), so it keeps its width as it toggles.
pub fn labels(s: &App, k: &Kit) -> bool {
    if s.custom.open {
        edit_labels(s, k)
    } else {
        fit(s, k, &visible_items(s)).0
    }
}

/// Whether a toolbar tool button is currently on (active tool or toggle mode).
pub(crate) fn pressed(s: &App, id: &str) -> bool {
    match id {
        "page-grid" => crate::arrange::grid_shown(s),
        _ => markup::pressed(s, id),
    }
}

fn tool_button(s: &App, k: &Kit, e: &'static Command, labels: bool) -> El {
    let Some((id, glyph)) = e.tool else { return el() };
    let enabled = e.is_enabled(s);
    let on = enabled && pressed(s, id);
    let keys = crate::keymap::label(id);
    let pair = split(id);
    let open = match pair {
        Some(Split::Sign) => s.edit.sg.menu_open,
        Some(Split::Stamp) => s.edit.sp.menu_open,
        Some(Split::TextBox) => crate::own_menu::open_under(s, "text-box-arrow"),
        _ => s.custom.menu == Some(id),
    };
    let active = on || open;
    let k = if active { crate::chrome::toolbar_on_kit(k.dark, s.large_icons) } else { k };
    let main = if labels {
        let b = Button::new(label(e)).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Large).icon(glyph).pressed(on).disabled(!enabled).help(e.name()).shortcut(keys).on_press(move |s: &mut App, tx: &mut Tx| e.run(s, tx));
        if pair.is_some() { b.skin_with(segment) } else { b }.build(k).px(TOOL_PAD)
    } else {
        let b = IconButton::new(glyph).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).pressed(on).disabled(!enabled).help(e.name()).shortcut(keys).on_press(move |s: &mut App, tx: &mut Tx| e.run(s, tx));
        if pair.is_some() { b.skin_with(segment).width(icon_side(k) - 4.0) } else { b }.build(k)
    };
    let main = main.key(format!("tool-{id}")).preserve_focus_on_press(true);
    let Some(pair) = pair else { return main };
    let arrow = match pair {
        Split::Sign => crate::edit::sign::arrow(s, k),
        Split::Stamp => crate::edit::stamping::arrow(s, k),
        Split::TextBox => markup::text_box_arrow(s, k),
        Split::Mark(_) | Split::Draw => options(s, k, id, pair).build(k, &mut Vec::new()),
    };
    // Rune mirrors the padding and corners together with the row in RTL.
    let main = if labels { main.pr(SEAM_PAD) } else { main };
    let r = btn_metrics(k).radius;
    // The hairline sits over the join without taking a point away from either hit target.
    let line = el().size(1.0, icon_side(k) * 0.5).fill(k.c.icon_base.alpha(0.22)).a11y_hidden();
    let seam = row().w(0.0).child(if active { line } else { line.group_opacity(0.0, 1.0) });
    let wrap = row().key(format!("tool-wrap-{id}")).gap(0.0).center_y().radius(r)
        .hover_group_pointer().child(main.corners([r, 0.0, 0.0, r])).child(seam).child(arrow);
    if active {
        wrap.fill(k.c.pressed)
    } else {
        let wash = crate::chrome::on_kit(k.dark).c.pressed;
        k.hover_surface(wrap, Color::TRANSPARENT, wash.alpha(wash.a * 0.5), false, true)
    }
}

/// The pair owns the active wash; each target keeps its own hover, press and focus feedback.
fn segment(mut skin: rune_kit::ButtonSkin) -> rune_kit::ButtonSkin {
    skin.fill = Color::TRANSPARENT;
    skin
}

pub fn arrow_button(k: &Kit, key: &str, name: &str, open: bool, f: impl Fn(&mut App) + 'static) -> El {
    let r = btn_metrics(k).radius;
    let e = IconButton::from_el_with(|ink| rune::icon(&ic::CHEVRON_DOWN, 12.0).color(ink))
        .variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).width(ARROW_W)
        .skin_with(segment).help(t::tool_options(name)).expanded(open).on_press(f)
        .build(k).corners([0.0, r, r, 0.0])
        .key(key.to_string()).preserve_focus_on_press(true);
    // The seam side takes no slop, so the pair's main target keeps every point. Only the arrow's
    // outer edge widens by the toolbar gap to the 24 pt minimum target.
    if reader_i18n::Language::current().rtl() {
        e.hit_slop_edges(0.0, 0.0, 0.0, 4.0)
    } else {
        e.hit_slop_edges(0.0, 4.0, 0.0, 0.0)
    }
}

/// Each text mark offers just its own colours. Draw also offers shapes and fills.
fn options(s: &App, k: &Kit, id: &'static str, pair: Split) -> Menu {
    let key = format!("{id}-options");
    let open = s.custom.menu == Some(id);
    let name = crate::commands::tool(id).map_or("", label);
    let trigger = arrow_button(k, &format!("{id}-arrow"), name, open, move |s: &mut App| s.custom.menu = if s.custom.menu == Some(id) { None } else { Some(id) });
    let mut m = Menu::new(key).label(name).trigger(trigger).open(open).placement(Placement::BottomStart).on_close(|s: &mut App| s.custom.menu = None);
    // Closed, the trigger is all the frame needs: the rows and their swatches are built only while shown.
    if !open {
        return m;
    }
    let mk = &s.edit.mk;
    let at = if let Split::Mark(tool) = pair {
        markup::mark_color(s, tool)
    } else {
        m = m.group_label(t::draw());
        for (tool, words) in [(Tool::Ink, t::pen()), (Tool::Rect, t::markup_rectangle()), (Tool::Ellipse, t::markup_ellipse()), (Tool::Arrow, t::markup_arrow()), (Tool::Line, t::markup_line())] {
            m = m.item(MenuItem::new(words).checked(tool == mk.pen).on_select(move |s: &mut App| {
                s.custom.menu = None;
                markup::set_tool(s, tool);
            }));
        }
        m = m.separator();
        mk.ink
    };
    m = m.group_label(t::colour());
    for (i, (name, _)) in markup::COLORS.iter().enumerate() {
        let swatch = markup::swatch(markup::color(i, matches!(pair, Split::Mark(Tool::Highlight))), 14.0, crate::chrome::kit(false));
        m = m.item(MenuItem::new(name.text()).lead(swatch).checked(i == at).on_select(move |s: &mut App| {
            s.custom.menu = None;
            if let Split::Mark(tool) = pair {
                markup::pick_mark_color(s, tool, i);
            } else {
                markup::set_ink(s, i);
                if !s.edit.mk.tool.draws() {
                    let pen = s.edit.mk.pen;
                    markup::set_tool(s, pen);
                }
            }
        }));
    }
    if matches!(pair, Split::Draw) && matches!(mk.pen, Tool::Rect | Tool::Ellipse) {
        let pen = mk.pen;
        m = m.separator().group_label(t::markup_fill());
        for f in std::iter::once(None).chain((0..markup::FILLS).map(Some)) {
            let name = f.map_or(t::markup_fill_none(), markup::fill_name);
            let swatch = markup::fill_swatch(f, 14.0, crate::chrome::kit(false));
            m = m.item(MenuItem::new(name).lead(swatch).checked(f == mk.fill).on_select(move |s: &mut App| {
                s.custom.menu = None;
                s.edit.mk.fill = f;
                if s.edit.mk.tool != pen {
                    markup::set_tool(s, pen);
                }
            }));
        }
    }
    m
}

/// The tool group, between the toolbar's ends; while it's customised, its tools to drag. The
/// tools a narrow toolbar has no room for go into ⋯ (returned).
pub fn group(s: &App, k: &Kit) -> (El, Vec<&'static Command>) {
    if s.custom.open {
        let r = row().key("tool-group").padding(2.0).radius(9.0).border(1.0, k.c.border_strong).child(edit_row(s, k));
        return (r, Vec::new());
    }
    let tools = visible_items(s);
    let (labels, n) = fit(s, k, &tools);
    let g = row().key("tool-group").gap(TOOL_GAP).center_y().children(tools[..n].iter().map(|e| tool_button(s, k, e, labels)));
    (g, tools[n..].to_vec())
}

/// ⋯ after Find, the document's menu: tools the toolbar had no room for, then Insert after page n,
/// Pages, Add and Document, then Customize toolbar…. The app's items are the titlebar's ≡'s.
pub fn more(s: &App, k: &Kit, rest: &[&'static Command]) -> Menu {
    let open = s.custom.menu == Some("more");
    let trigger = IconButton::new(&ic::OUTLINE_DOTS)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::more())
        .expanded(open)
        .on_press(|s: &mut App| s.custom.menu = if s.custom.menu == Some("more") { None } else { Some("more") })
        .build(k)
        .key("more")
        .preserve_focus_on_press(true);
    let item = |e: &'static Command| {
        let mut i = MenuItem::new(e.title()).key(format!("more-{}", e.id())).aria_disabled(!e.is_enabled(s)).on_select_tx(move |s: &mut App, tx: &mut Tx| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
            e.run(s, tx);
        });
        if let Some((_, glyph)) = e.tool {
            i = i.icon(glyph);
        }
        let keys = crate::keymap::label(e.id());
        if keys.is_empty() { i } else { i.shortcut(keys) }
    };
    let mut m = Menu::new("more-menu").label(t::more()).trigger(trigger).open(open).placement(Placement::BottomEnd).min_width(220.0).on_close(|s: &mut App| {
        s.custom.menu = None;
        s.custom.page_appearance_open = false;
    });
    // Closed, the trigger is all the frame needs: the rows are built only while shown.
    if !open {
        return m;
    }
    // Every tool by what it's for, first: the panel it opens is under this button (toolbox.rs).
    if let Some(e) = crate::commands::by_id(crate::toolbox::ID).filter(|e| e.is_enabled(s)) {
        let mut i = MenuItem::new(e.title()).key("more-all-tools").icon(&crate::toolbox::TOOLBOX).on_select_tx(move |s: &mut App, tx: &mut Tx| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
            e.run(s, tx);
        });
        let keys = crate::keymap::label(e.id());
        if !keys.is_empty() {
            i = i.shortcut(keys);
        }
        m = m.item(i).separator();
    }
    if let Some(e) = crate::commands::by_id("ask-opencode").filter(|e| e.is_enabled(s)) {
        m = m.item(item(e).icon(&ic::MCP)).separator();
    }
    // Reading mode, when a narrow toolbar has no room for its button and the document is not a
    // reflowable book (which has its own Text options instead).
    if crate::chrome::narrow_frame(s) && !crate::commands::has_reflowable_document(s) {
        let keys = crate::keymap::label("reading-mode");
        let i = MenuItem::new(t::reading_mode()).key("more-reading-mode").icon(&crate::reading::view::READER).checked(crate::reading::active(s)).on_select(|s: &mut App| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
            crate::nav::jump(s, crate::reading::toggle);
        });
        m = m.item(if keys.is_empty() { i } else { i.shortcut(keys) }).separator();
    }
    if crate::commands::has_reflowable_document(s) {
        let i = MenuItem::new(t::mobile_text_options()).key("more-text-options").icon(&crate::reading::view::AA).on_select_tx(|s: &mut App, tx: &mut Tx| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
            crate::book_style::toggle_and_focus(s, tx);
        });
        m = m.item(i).separator();
    }
    if let Some(e) = crate::commands::by_id("dark-pages").filter(|e| e.is_enabled(s)) {
        m = m.item(item(e).icon(&ic::APPEARANCE).checked(s.dark_pages()));
        if !crate::reading::active(s) && !crate::present::is_active(s) {
            m = m.item(page_appearance_menu(s, k));
        }
        m = m.separator();
    }
    // Show notes, checked while markers show; before it the
    // notes' list, when a narrow toolbar has no room for its button.
    if crate::commands::has_editable_document(s) {
        if crate::chrome::narrow_frame(s) {
            let keys = crate::keymap::label("notes");
            let i = MenuItem::new(t::notes()).key("more-notes").icon(&ic::COMMENT).checked(s.edit.nt.open).on_select(|s: &mut App| {
                s.custom.menu = None;
                s.custom.page_appearance_open = false;
                crate::edit::notes::toggle(s);
            });
            m = m.item(if keys.is_empty() { i } else { i.shortcut(keys) });
        }
        let keys = crate::keymap::label("show-notes");
        let i = MenuItem::new(t::show_notes()).key("more-show-notes").icon(&ic::COMMENT).checked(crate::edit::notes::markers_on()).on_select(|s: &mut App| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
            crate::edit::notes::toggle_markers(s);
        });
        m = m.item(if keys.is_empty() { i } else { i.shortcut(keys) }).separator();
    }
    for e in rest {
        let i = item(e);
        m = m.item(if e.id() == "page-grid" { i.checked(crate::arrange::grid_shown(s)) } else { i });
    }
    if !rest.is_empty() {
        m = m.separator();
    }
    // The inserts under where they go, and the page dialogs (`page_commands`: Extract, which acts
    // on selected pages, is the strip's).
    if crate::commands::has_editable_document(s) {
        use crate::edit::page_commands::{self, Scope};
        let close = |s: &mut App| {
            s.custom.menu = None;
            s.custom.page_appearance_open = false;
        };
        m = page_commands::add_to(m.group_label(t::insert_after_page(page_commands::insert_gap(s))), s, |c| c.scope == Scope::Gap, None, close).separator();
        m = page_commands::add_to(m.group_label(t::pages()), s, |c| c.scope == Scope::Document, None, close).separator();
    }
    let read_only = s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| !d.is_editable());
    let mut convert = if crate::commands::can_convert_to_pdf(s) { crate::commands::by_id("convert-to-pdf") } else { None };
    let groups: [(&str, &[&str]); 2] = [(t::more_add(), &["image", "measure"]), (t::more_document(), &["reduce", "encrypt", "flatten-forms-and-markup", "replace-pages", "print"])];
    for (title, ids) in groups {
        let mut tools: Vec<&'static Command> = ids.iter().filter_map(|id| crate::commands::by_id(id)).filter(|c| !read_only || c.applies_to_document(s)).collect();
        if title == t::more_document() && let Some(e) = convert.take() {
            tools.push(e);
        }
        if tools.is_empty() {
            continue;
        }
        m = m.group_label(title);
        for e in tools {
            m = m.item(item(e));
        }
        m = m.separator();
    }
    if let Some(e) = convert {
        m = m.group_label(t::more_document()).item(item(e)).separator();
    }
    let plugin_tools = plugins::actions(s, Hook::Tool);
    if !plugin_tools.is_empty() {
        m = m.group_label(t::plugins_title());
        for action in plugin_tools {
            let key = format!("more-plugin-{}", action.key);
            m = m.item(MenuItem::new(action.label.clone()).key(key).icon(&ic::EXTENSIONS).on_select_tx(move |s: &mut App, tx: &mut Tx| {
                s.custom.menu = None;
                s.custom.page_appearance_open = false;
                plugins::invoke(s, &action, tx);
            }));
        }
        m = m.separator();
    }
    // No tool icon: its own, so its words line up with the rows above. The app's items (Settings,
    // All commands, the update) are the titlebar's ≡'s.
    if let Some(e) = crate::commands::by_id("customize-toolbar") {
        m = m.item(item(e).icon(&ic::OUTLINE_SLIDERS));
    }
    m
}

/// The open ▾ or ⋯ menu, in the window's layer.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let tk = crate::chrome::toolbar_kit(k.dark, s.large_icons);
    match s.custom.menu {
        Some("more") => {
            let rest = if crate::reading::active(s) { Vec::new() } else { group(s, tk).1 };
            let _ = more(s, k, &rest).build(k, layer);
        }
        Some(crate::toolbox::ID) => {
            // Under its own button for a person who put it in the toolbar, else under ⋯.
            let shown = !crate::reading::active(s) && items(s).iter().any(|e| e.id() == crate::toolbox::ID) && !group(s, tk).1.iter().any(|e| e.id() == crate::toolbox::ID);
            crate::toolbox::layer(s, k, if shown { "tool-all-tools" } else { "more" }, layer);
        }
        Some(id) => {
            if let Some(pair @ (Split::Mark(_) | Split::Draw)) = split(id) {
                let _ = options(s, k, id, pair).build(k, layer);
            }
        }
        None => {}
    }
    layer.extend(drag_el(s, k));
}

/// A right-click on the toolbar: Customize toolbar…, Show tool labels, and Large icons.
pub fn context(s: &mut App, p: PointerPress, _tx: &mut Tx) {
    use crate::own_menu::{Item, Rows};
    let rows = Rows::new()
        .item(Item::new("customize", t::customize_toolbar()).icon(&rune_theme_opencode::icons::OUTLINE_SLIDERS))
        .item(Item::new("labels", t::show_tool_labels()).checked(!s.hide_labels))
        .item(Item::new("large-icons", t::large_toolbar_icons()).checked(s.large_icons))
        .done();
    crate::own_menu::open(s, t::customize_toolbar(), rows, p, |s, picked, tx| match picked {
        "customize" => customize(s),
        "labels" => {
            s.hide_labels = !s.hide_labels;
            keep(s);
        }
        "large-icons" => {
            s.large_icons = !s.large_icons;
            keep(s);
            // Changing toolbar height resizes the pages below it: land at once (DESIGN.md).
            tx.instant();
        }
        _ => {}
    });
}

/// ⋯ ▸ Page appearance: the six per-tab choices as one radio group plus Change page colours…
fn page_appearance_menu(s: &App, k: &Kit) -> MenuItem {
    let current = s.page_theme_override();
    let choice = |id: &'static str, label: &str, preset: Option<PagePreset>, lead: Option<El>| {
        let mut item = MenuItem::new(label.to_string())
            .key(format!("more-{id}"))
            .checked(current == preset)
            .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                s.custom.menu = None;
                s.custom.page_appearance_open = false;
                tx.instant();
                s.set_page_preset(s.active, preset);
            });
        if let Some(lead) = lead {
            item = item.lead(lead);
        }
        MenuEntry::item(item)
    };
    let entries = vec![
        choice("page-appearance-default", t::page_appearance_use_default(), None, Some(default_page_swatch(s, k))),
        MenuEntry::Separator,
        choice("page-appearance-original", t::page_appearance_original(), Some(PagePreset::Original), Some(page_preset_swatch(s, k, PagePreset::Original))),
        choice("page-appearance-sepia", t::page_appearance_sepia(), Some(PagePreset::Sepia), Some(page_preset_swatch(s, k, PagePreset::Sepia))),
        choice("page-appearance-sage", t::page_appearance_sage(), Some(PagePreset::Sage), Some(page_preset_swatch(s, k, PagePreset::Sage))),
        choice("page-appearance-dark", t::page_appearance_dark(), Some(PagePreset::Dark), Some(page_preset_swatch(s, k, PagePreset::Dark))),
        choice("page-appearance-custom", t::page_appearance_custom(), Some(PagePreset::Custom), Some(page_preset_swatch(s, k, PagePreset::Custom))),
        MenuEntry::Separator,
        MenuEntry::item(
            MenuItem::new(t::page_appearance_change_colours())
                .key("more-page-appearance-change-colours")
                .lead(el().size(14.0, 14.0))
                .on_select_tx(|s: &mut App, tx: &mut Tx| {
                    s.custom.menu = None;
                    s.custom.page_appearance_open = false;
                    crate::settings::open_page_colours(s, tx);
                }),
        ),
    ];
    MenuItem::new(t::page_appearance())
        .key("more-page-appearance")
        .icon(&ic::APPEARANCE)
        .submenu(entries, s.custom.page_appearance_open)
        .on_submenu(|s: &mut App, open| s.custom.page_appearance_open = open)
}

/// The resolved default page theme's paper and ink as a small swatch for the ⋯ submenu.
fn default_page_swatch(s: &App, k: &Kit) -> El {
    page_theme_swatch(s.default_page_theme(), k)
}

/// A preset's paper and ink as a small swatch for the ⋯ submenu.
fn page_preset_swatch(s: &App, k: &Kit, preset: PagePreset) -> El {
    page_theme_swatch(preset.resolve(s.page_prefs.custom_paper, s.page_prefs.custom_ink, s.page_prefs.keep_images), k)
}

fn page_theme_swatch(theme: reader_core::PageTheme, k: &Kit) -> El {
    let paper = theme.paper();
    let ink = theme.ink_color();
    let border = if k.dark { k.c.border_strong } else { k.c.border_base };
    el()
        .size(14.0, 14.0)
        .radius(4.0)
        .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
        .border(1.0, border)
        .center()
        .child(el().size(4.0, 4.0).radius(2.0).fill(Color::srgb_u8(ink[0], ink[1], ink[2])))
}

// ---- Customising the group ----

/// The group being customised (the grid of tools open, and a tool being dragged between them), and
/// the ▾ or ⋯ menu open.
#[derive(Default)]
pub struct Custom {
    pub open: bool,
    pub menu: Option<&'static str>,
    drag: Option<Dragging>,
    /// The ⋯ menu's Page appearance submenu open.
    pub page_appearance_open: bool,
    /// The row's tiles and the grid, as last laid out, in window points: `[x, y, w, h]`.
    row_at: [f32; 4],
    grid_at: [f32; 4],
    tiles_at: [f32; 4],
}

/// A tool picked up: from the row (its index there) or the grid.
struct Dragging {
    id: &'static str,
    from: Option<usize>,
    /// The overlay's place at the press (the tool's square, in window points), the pointer's
    /// there, and the travel since.
    origin: [f32; 2],
    pointer: [f32; 2],
    /// Whether the row flows right to left (Rune mirrors absolute placements there).
    rtl: bool,
    travel: Live<[f32; 2]>,
    started: bool,
    zone: Zone,
}

/// Where a dragged tool would go if let go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    /// Into the row, before the tool at this index (of the row without it).
    Row(usize),
    /// Just off the row: it shows as a ghost in its slot and goes back there.
    Ghost,
    /// Over the grid: back to it.
    Grid,
    /// Far enough off the row to be removed.
    Trash,
    /// From the grid, nowhere it can go.
    Away,
}

/// How far off the row a tool is dragged before it turns into the trash.
const THRESHOLD: f32 = 44.0;
/// Pointer travel before a press becomes a drag.
const SLOP: f32 = 4.0;
/// The grid's tiles: the tool's button over its name.
const TILE_W: f32 = 100.0;
// Room for a name on three lines under its button: translations run longer than a tile is wide.
const TILE_H: f32 = 82.0;
const TILE_GAP: f32 = 4.0;

/// A tool's square in the grid and, by default, in the row being customised.
const BUTTON: f32 = 28.0;
/// Gap between tiles in the customised row and the grid's buttons.
const ROW_GAP: f32 = 2.0;

fn row_button(s: &App) -> f32 {
    if s.large_icons { crate::chrome::TOOLBAR_BTN_LARGE } else { BUTTON }
}

fn row_icon(s: &App) -> f32 {
    if s.large_icons { crate::chrome::TOOLBAR_ICON_LARGE } else { 16.0 }
}

/// Customize toolbar…: the grid opens under the toolbar, its group's tools to drag.
pub fn customize(s: &mut App) {
    s.custom.menu = None;
    s.custom.open = true;
    s.mark_dirty();
}

/// Closes the grid (Done, Esc, the customise button).
pub fn close(s: &mut App) {
    s.custom.open = false;
    s.custom.drag = None;
}

/// Every tool in the commands' table, in its order: what the grid offers.
pub fn all_tools() -> impl Iterator<Item = &'static Command> {
    crate::commands::all().iter().filter(|e| e.tool.is_some())
}

/// The group's tool ids as it shows them.
fn list(s: &App) -> Vec<&'static str> {
    items(s).into_iter().filter_map(|e| e.tool.map(|(id, _)| id)).collect()
}

/// The row without the tool being dragged from it.
fn base(s: &App, d: &Dragging) -> Vec<&'static str> {
    let mut ids = list(s);
    if let Some(i) = d.from
        && i < ids.len()
    {
        ids.remove(i);
    }
    ids
}

/// The ids for the settings file: none while they're the default's.
fn save(s: &mut App, ids: Vec<&'static str>) {
    let ids: Vec<String> = ids.into_iter().map(String::from).collect();
    s.tool_ids = if ids.iter().map(String::as_str).eq(DEFAULT.iter().copied()) { None } else { Some(ids) };
    keep(s);
}

fn inside(r: [f32; 4], p: [f32; 2], pad: [f32; 2]) -> bool {
    p[0] >= r[0] - pad[0] && p[0] <= r[0] + r[2] + pad[0] && p[1] >= r[1] - pad[1] && p[1] <= r[1] + r[3] + pad[1]
}

/// Where the tool would go with the pointer at `p` (window points), using variable-width tiles.
fn zone(s: &App, d: &Dragging, p: [f32; 2], dx: f32) -> Zone {
    let r = s.custom.row_at;
    let tk = crate::chrome::toolbar_kit(false, s.large_icons);
    let show_labels = edit_labels(s, tk);
    let base_ids = base(s, d);
    let drag_w = edit_tile_w(tk, d.id, show_labels);
    let base_w = edit_row_w(tk, &base_ids, show_labels);
    let full_w = if base_ids.is_empty() { drag_w } else { base_w + ROW_GAP + drag_w };
    let r_center = r[0] + r[2] * 0.5;
    let band_w = full_w.max(r[2]);
    let band = [r_center - band_w * 0.5, r[1], band_w, r[3]];
    if inside(band, p, [24.0, 10.0]) {
        let mut at_idx = 0;
        let mut cursor = 0.0;
        if d.from.is_some() {
            let row_left = r_center - full_w * 0.5;
            let center = (d.origin[0] + drag_w * 0.5 + dx) - row_left;
            let rel_center = if d.rtl { full_w - center } else { center };
            for id in &base_ids {
                let w = edit_tile_w(tk, id, show_labels);
                let mid = cursor + (drag_w + w + ROW_GAP) * 0.5;
                if mid < rel_center {
                    at_idx += 1;
                }
                cursor += w + ROW_GAP;
            }
        } else {
            let base_left = r_center - base_w * 0.5;
            let rel_x = if d.rtl { r_center + base_w * 0.5 - p[0] } else { p[0] - base_left };
            for id in &base_ids {
                let w = edit_tile_w(tk, id, show_labels);
                if cursor + w * 0.5 < rel_x {
                    at_idx += 1;
                }
                cursor += w + ROW_GAP;
            }
        }
        return Zone::Row(at_idx);
    }
    // Just off the row it stays the row's (a ghost); past the threshold, over the grid it goes
    // back there, anywhere else to the trash.
    let off = |v: f32, lo: f32, hi: f32| if v < lo { lo - v } else if v > hi { v - hi } else { 0.0 };
    let far = off(p[1], band[1], band[1] + band[3]).max(off(p[0], band[0], band[0] + band[2]));
    match (d.from, far > THRESHOLD, inside(s.custom.grid_at, p, [0.0, 0.0])) {
        (Some(_), false, _) => Zone::Ghost,
        (_, _, true) => Zone::Grid,
        (Some(_), true, false) => Zone::Trash,
        (None, _, false) => Zone::Away,
    }
}

/// A press and drag on a tool, in the row (`from`) or the grid. Moves only move the live
/// travel unless the target changes, so a drag draws no new view on most frames.
/// `elem` is the pressed element's place and `origin` its square's, in window points.
fn on_drag(s: &mut App, d: &mut Drag, tx: &mut Tx, id: &'static str, from: Option<usize>, elem: [f32; 2], origin: [f32; 2]) {
    match d.phase {
        Phase::Down => {
            let pointer = [elem[0] + d.start_x, elem[1] + d.start_y];
            s.custom.drag = Some(Dragging { id, from, origin, pointer, rtl: d.rtl, travel: Live::new([0.0, 0.0]), started: false, zone: Zone::Ghost });
            tx.live_only();
        }
        Phase::Move => {
            let (was_started, pointer) = {
                let Some(drag) = &mut s.custom.drag else { return };
                if !drag.started && d.dx.hypot(d.dy) < SLOP {
                    tx.live_only();
                    return;
                }
                let was_started = drag.started;
                drag.started = true;
                drag.travel.set([d.dx, d.dy]);
                (was_started, drag.pointer)
            };
            let p = [pointer[0] + d.dx, pointer[1] + d.dy];
            let z = match &s.custom.drag {
                Some(drag) => zone(s, drag, p, d.dx),
                None => return,
            };
            let Some(drag) = &mut s.custom.drag else { return };
            if was_started && z == drag.zone {
                tx.live_only();
                return;
            }
            drag.zone = z;
        }
        Phase::Up => {
            let Some(drag) = s.custom.drag.take() else { return };
            if !drag.started || d.cancelled() {
                return;
            }
            let mut ids = base(s, &drag);
            match (drag.zone, drag.from) {
                (Zone::Row(at), _) => {
                    ids.insert(at.min(ids.len()), drag.id);
                    save(s, ids);
                }
                (Zone::Grid | Zone::Trash, Some(_)) => save(s, ids),
                _ => {}
            }
        }
    }
}

/// The row's tool with the keyboard on it, by its place.
fn focused_tile(s: &App, tx: &Tx) -> Option<usize> {
    let id = tx.focused()?.strip_prefix("tile-")?;
    list(s).iter().position(|t| *t == id)
}

/// ⌫ on a tool in the row being customised: back to the grid.
pub fn remove_focused(s: &mut App, tx: &mut Tx) {
    let Some(i) = focused_tile(s, tx) else { return };
    let mut ids = list(s);
    ids.remove(i);
    save(s, ids);
}

/// ⌥← and ⌥→ on a tool in the row being customised: one place along, the keyboard with it.
pub fn move_focused(s: &mut App, tx: &mut Tx, forward: bool) {
    let Some(i) = focused_tile(s, tx) else { return };
    let mut ids = list(s);
    let to = if forward { i + 1 } else { i.wrapping_sub(1) };
    if to < ids.len() {
        ids.swap(i, to);
        save(s, ids);
    }
}

/// A tool's square, as the row, grid and dragged overlay draw it.
fn square(k: &Kit, icon: &'static Icon, side: f32, glyph: f32) -> El {
    let c = &k.c;
    let radius = if side > BUTTON { 10.0 } else { k.radius.md };
    el().size(side, side).radius(radius).center().child(rune::icon(icon, glyph).color(c.icon_base))
}

fn icon_of(id: &str) -> &'static Icon {
    crate::commands::tool(id).and_then(|e| e.tool).map_or(&ic::OUTLINE_DOTS, |(_, i)| i)
}

/// A tile's face while customising: its icon square without words, else its labelled face.
fn tile_face(k: &Kit, id: &str, labels: bool, side: f32, glyph: f32) -> El {
    if !labels {
        return square(k, icon_of(id), side, glyph);
    }
    let Some(e) = crate::commands::tool(id) else {
        return square(k, icon_of(id), side, glyph);
    };
    let bm = btn_metrics(k);
    let radius = if side > BUTTON { 10.0 } else { bm.radius };
    let w = edit_tile_w(k, id, true);
    row()
        .size(w, side)
        .px(bm.padding_x)
        .gap(6.0)
        .center_y()
        .radius(radius)
        .child(rune::icon(icon_of(id), glyph).color(k.c.icon_base))
        .child(text(label(e)).font(k.ty.ui).color(k.c.text_base).max_lines(1))
}

/// Places `ids` along the customised row with variable-width tiles, leaving `gap`'s width at index
/// `g` for a dragged tile. Returns each tile's x, the gap's x, and the row's total width.
fn edit_layout(k: &Kit, ids: &[&str], labels: bool, gap: Option<(usize, f32)>) -> (Vec<f32>, Option<f32>, f32) {
    let mut xs = Vec::with_capacity(ids.len());
    let mut gap_x = None;
    let mut cursor = 0.0;
    for (i, id) in ids.iter().copied().enumerate() {
        if let Some((g, gw)) = gap
            && g == i
        {
            gap_x = Some(cursor);
            cursor += gw + ROW_GAP;
        }
        xs.push(cursor);
        cursor += edit_tile_w(k, id, labels) + ROW_GAP;
    }
    if let Some((g, gw)) = gap
        && g >= ids.len()
    {
        gap_x = Some(cursor);
        cursor += gw + ROW_GAP;
    }
    let total = if cursor > 0.0 { cursor - ROW_GAP } else { 0.0 };
    (xs, gap_x, total)
}

/// A tile's x in the full customised row (without a drag gap).
fn edit_tile_x(s: &App, k: &Kit, index: usize) -> f32 {
    let ids = list(s);
    let labels = edit_labels(s, k);
    ids.iter().take(index).map(|id| edit_tile_w(k, id, labels) + ROW_GAP).sum()
}

/// The row being customised: every tool at its place, the gap a dragged one would land in (or
/// its ghost, in its slot), neighbours springing aside as the gap moves. The tool being dragged
/// keeps its element (it holds the pointer) as the ghost, or unseen; only its square takes a new
/// key, so it mounts again as the drag ends and flies from the pointer to where it lands.
fn edit_row(s: &App, k: &Kit) -> El {
    let drag = s.custom.drag.as_ref().filter(|d| d.started);
    let ids = match drag {
        Some(d) => base(s, d),
        None => list(s),
    };
    let gap = drag.and_then(|d| match (d.zone, d.from) {
        (Zone::Row(at), _) => Some(at),
        (Zone::Ghost, Some(i)) => Some(i),
        _ => None,
    });
    let show_labels = edit_labels(s, k);
    let gap_spec = gap.zip(drag).map(|(g, d)| (g, edit_tile_w(k, d.id, show_labels)));
    let (xs, gap_x, end) = edit_layout(k, &ids, show_labels, gap_spec);
    let (btn, glyph) = (row_button(s), row_icon(s));
    let radius = if s.large_icons { 10.0 } else if show_labels { btn_metrics(k).radius } else { k.radius.md };
    let mut tiles = el().key("tools-buttons").size(end.max(btn), btn).animated_changes().on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
        s.custom.row_at = r;
        tx.live_only();
    });
    let tile = |id: &'static str, key: String, at: f32, from: usize, square_key: &'static str, shown: f32| {
        let tile_w = edit_tile_w(k, id, show_labels);
        let mut sq = tile_face(k, id, show_labels, btn, glyph).key(square_key);
        if square_key == "square" {
            sq = sq.matched(format!("tool-{id}"));
        }
        // Its focus ring inside it: the row clips to the tools' height.
        let t = el().key(key).focusable(true).focus_ring(2.0, -2.0, k.c.border_focus).focus_ring_radius(radius).absolute(at, 0.0).size(tile_w, btn).opacity(shown).cursor(rune::Cursor::Grab).child(sq).on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            // Where it was when pressed: its place in the row as it was then. Rune mirrors
            // absolute placements in a right-to-left row, so convert to window points.
            let tk = crate::chrome::toolbar_kit(false, s.large_icons);
            let labels = edit_labels(s, tk);
            let x = edit_tile_x(s, tk, from);
            let x = if d.rtl { s.custom.row_at[2] - x - edit_tile_w(tk, id, labels) } else { x };
            let at = [s.custom.row_at[0] + x, s.custom.row_at[1]];
            on_drag(s, d, tx, id, Some(from), at, at)
        });
        t.role("button").label(crate::commands::tool(id).map_or_else(|| id.to_string(), |e| e.name()))
    };
    // Indices in the full row, for the drag each tile starts.
    let from = drag.and_then(|d| d.from);
    for (i, id) in ids.iter().copied().enumerate() {
        let full = match from {
            Some(f) if i >= f => i + 1,
            _ => i,
        };
        tiles = tiles.child(tile(id, format!("tile-{id}"), xs[i], full, "square", 1.0));
    }
    if let Some(d) = drag
        && let Some(f) = d.from
    {
        let ghost = d.zone == Zone::Ghost;
        let at = gap_x.unwrap_or(0.0);
        tiles = tiles.child(tile(d.id, format!("tile-{}", d.id), at, f, "ghost", if ghost { 0.3 } else { 0.0 }));
    }
    tiles
}

/// The grid under the toolbar while customising: every tool not in the group, to drag into it;
/// the group's own come back here when dragged off it.
pub fn grid_el(s: &App, k: &Kit) -> Option<El> {
    if !s.custom.open || s.tab().is_none_or(|t| t.doc.is_none()) {
        return None;
    }
    let c = &k.c;
    let in_row = list(s);
    let pool: Vec<(&'static str, String, &'static Icon)> =
        all_tools().filter_map(|e| e.tool.map(|(id, icon)| (id, e.name(), icon))).filter(|(id, _, _)| !in_row.contains(id)).collect();
    let dragging = s.custom.drag.as_ref().filter(|d| d.started);
    let width = (s.canvas[0] - 2.0 * crate::chrome::INSET - 24.0).max(TILE_W);
    let cols = ((width + TILE_GAP) / (TILE_W + TILE_GAP)).floor().max(1.0) as usize;
    let rows = pool.len().div_ceil(cols);
    let mut grid = el()
        .key("tools-grid-tiles")
        .size(cols as f32 * (TILE_W + TILE_GAP) - TILE_GAP, rows as f32 * (TILE_H + TILE_GAP) - TILE_GAP)
        .animated_changes()
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            s.custom.tiles_at = r;
            tx.live_only();
        });
    for (n, (id, name, icon)) in pool.into_iter().enumerate() {
        let (x, y) = ((n % cols) as f32 * (TILE_W + TILE_GAP), (n / cols) as f32 * (TILE_H + TILE_GAP));
        let lifted = dragging.is_some_and(|d| d.from.is_none() && d.id == id);
        // Keyed apart while lifted, so it mounts again as it's let go and the tool flies home.
        let mut sq = square(k, icon, BUTTON, 16.0).fill(c.layer_02).key(if lifted { "lifted" } else { "square" });
        if !lifted {
            sq = sq.matched(format!("tool-{id}-grid"));
        }
        let tile = col()
            .key(format!("grid-{id}"))
            .absolute(x, y)
            .size(TILE_W, TILE_H)
            .pt(6.0)
            .gap(4.0)
            .items_center()
            .radius(k.radius.md)
            .opacity(if lifted { 0.3 } else { 1.0 })
            .role("button")
            .label(t::tools_add(&name))
            .help(t::tools_add_help(&name))
            .cursor(rune::Cursor::Grab)
            .focusable(true)
            .focus_ring(2.0, 1.0, c.border_focus)
            .focus_ring_radius(k.radius.md)
            .preserve_focus_on_press(true)
            .on_press(move |s: &mut App| {
                let mut ids = list(s);
                ids.push(id);
                save(s, ids);
            })
            .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
                let x = if d.rtl { s.custom.tiles_at[2] - x - TILE_W } else { x };
                let tile = [s.custom.tiles_at[0] + x, s.custom.tiles_at[1] + y];
                on_drag(s, d, tx, id, None, tile, [tile[0] + (TILE_W - BUTTON) / 2.0, tile[1] + 6.0])
            })
            .child(sq)
            .child(text(name.clone()).font(k.ty.small).color(c.text_muted).max_lines(3).align(rune::Align::Center).max_w(TILE_W - 8.0));
        grid = grid.child(tile);
    }
    let over = dragging.is_some_and(|d| d.zone == Zone::Grid);
    let head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(text(t::tools_customize_note()).font(k.ty.ui).color(c.text_muted).grow(1.0).truncate())
        .child(Checkbox::new(!s.hide_labels).label(t::show_tool_labels()).on_toggle(|s: &mut App| {
            s.hide_labels = !s.hide_labels;
            keep(s);
        }).build(k).key("tools-labels"))
        .child(Checkbox::new(s.large_icons).label(t::large_toolbar_icons()).on_toggle_tx(|s: &mut App, tx: &mut Tx| {
            s.large_icons = !s.large_icons;
            keep(s);
            tx.instant();
        }).build(k).key("tools-large-icons"))
        .children(s.tool_ids.is_some().then(|| Button::new(t::reset_to_default()).variant(ButtonVariant::Ghost).on_press(|s: &mut App| {
            s.tool_ids = None;
            keep(s);
        }).build(k).key("tools-reset").preserve_focus_on_press(true)))
        .child(Button::new(t::done()).variant(ButtonVariant::Submit).on_press(close).build(k).key("tools-done").preserve_focus_on_press(true));
    let grid_scroll = col()
        .key("tools-grid-scroll")
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(grid)
        .scroll_bar(k);
    let mut panel = col()
        .key("tools-grid")
        .pin(Some(crate::chrome::INSET), Some(crate::chrome::INSET), Some(crate::chrome::INSET), None)
        .padding(12.0)
        .gap(12.0)
        .radius(10.0)
        .fill(c.bg_base)
        .border(if over { 2.0 } else { 1.0 }, if over { c.border_focus } else { c.border_base })
        .hit()
        .animated_changes()
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            s.custom.grid_at = r;
            tx.live_only();
        })
        .child(head)
        .child(grid_scroll);
    if s.canvas[1] > 0.0 {
        panel = panel.max_h((s.canvas[1] - 2.0 * crate::chrome::INSET).max(0.0));
    }
    Some(k.elevate(panel, &k.elevation.floating))
}

/// The dragged tool, over everything, following the pointer through its live travel: its
/// square, or the trash once it's far enough off the row to be removed.
fn drag_el(s: &App, k: &Kit) -> Option<El> {
    let d = s.custom.drag.as_ref().filter(|d| d.started)?;
    let c = &k.c;
    let trash = d.zone == Zone::Trash;
    let tk = crate::chrome::toolbar_kit(k.dark, s.large_icons);
    let e = if d.from.is_some() {
        let (side, glyph) = (row_button(s), row_icon(s));
        let show_labels = edit_labels(s, tk);
        let tile_w = edit_tile_w(tk, d.id, show_labels);
        if trash {
            let radius = if side > BUTTON { 10.0 } else { k.radius.md };
            // Keep the trash icon under the pointer within the wide labelled button's extent.
            let x = d.origin[0] + (d.pointer[0] - d.origin[0] - side * 0.5).clamp(0.0, (tile_w - side).max(0.0));
            el().size(side, side).radius(radius).center().fill(c.danger.bg).border(1.0, c.danger.border).child(rune::icon(&ic::TRASH, glyph).color(c.danger.fg)).absolute(x, d.origin[1])
        } else {
            tile_face(tk, d.id, show_labels, side, glyph).fill(c.bg_base).border(1.0, c.border_base).absolute(d.origin[0], d.origin[1])
        }
    } else {
        square(k, icon_of(d.id), BUTTON, 16.0).fill(c.bg_base).border(1.0, c.border_base).absolute(d.origin[0], d.origin[1])
    };
    // Its flight id: the row's tile where it lands (or goes back), else the grid's.
    let id = match (d.zone, d.from) {
        (Zone::Row(_), _) | (Zone::Ghost, Some(_)) => format!("tool-{}", d.id),
        _ => format!("tool-{}-grid", d.id),
    };
    // `d.origin` is in physical window points; `kit-root` is RTL in RTL locales, so keep the overlay placement unmirrored while its inner tile face still mirrors.
    let e = e.unmirrored().key("tool-drag").live_offset(&d.travel).matched(id).cursor(rune::Cursor::Grabbing);
    Some(k.elevate(e, &k.elevation.floating))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_page_pdf() -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n");
        push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        push_obj(b"4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        push_obj(b"5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    fn test_app(canvas: [f32; 2], pages: usize, zoom: f32) -> App {
        let doc = reader_core::Document::from_bytes(three_page_pdf(), None).expect("open pdf");
        let mut app = crate::app::init();
        app.viewport = [canvas[0], canvas[1] - 200.0];
        app.canvas = canvas;
        app.scale = 1.0;
        app.sidebar = false;
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.doc = Some(doc);
        let sizes = std::sync::Arc::new(vec![reader_core::Size::new(600.0, 800.0); pages]);
        tab.view.layout = crate::layout::Layout::new(sizes, zoom, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn custom_app(canvas: [f32; 2], pages: usize, zoom: f32) -> App {
        // Exercise saved layouts from before Underline and Strike-through joined the defaults.
        let mut app = test_app(canvas, pages, zoom);
        app.tool_ids = Some(CUSTOM.iter().map(|id| id.to_string()).collect());
        app
    }

    fn toolbar_view(s: &App, cx: &mut rune::Cx<App>) -> El {
        toolbar_base(s, cx, false)
    }

    fn toolbar_view_rtl(s: &App, cx: &mut rune::Cx<App>) -> El {
        toolbar_base(s, cx, true)
    }

    fn toolbar_base(s: &App, cx: &mut rune::Cx<App>, rtl: bool) -> El {
        let k = crate::chrome::kit(false);
        let mut layer = Vec::new();
        crate::tools::layers(s, k, &mut layer);
        let under = match s.own_menu.as_ref().map(|o| o.at.clone()) {
            Some(crate::own_menu::At::Under(key)) => cx.window_layout_with(key.as_str(), |r| r),
            _ => None,
        };
        crate::own_menu::layer(s, k, under, Some(s.canvas[0]), &mut layer);
        let body = col().w_full().grow(1.0).min_h(0.0).children(grid_el(s, k));
        let base = col()
            .w_full()
            .h_full()
            .child(crate::chrome::toolbar(s, k).w(s.canvas[0]))
            .child(body);
        let root = rune_kit::root(base, layer);
        if rtl { root.dir(rune::Direction::Rtl) } else { root }
    }

    fn visible_texts_in(rt: &rune::Runtime<App>, key: &str) -> Vec<String> {
        let Some((area, _)) = rt.presented(key) else { return Vec::new() };
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.opacity > 0.01 && e.text.is_some())
            .filter_map(|e| {
                let r = e.rect;
                let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
                let inside = cx >= area[0] - 0.5 && cx <= area[0] + area[2] + 0.5 && cy >= area[1] - 0.5 && cy <= area[1] + area[3] + 0.5;
                inside.then_some(e.text.unwrap_or_default())
            })
            .collect()
    }

    const CUSTOM: [&str; 7] = ["highlight", "note", "draw", "edit-text", "text-box", "sign", "stamps"];
    const SEVEN: [&str; 7] = ["Highlight", "Note", "Draw", "Edit", "Add text", "Sign", "Stamp"];

    fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.presented(key).unwrap_or_else(|| panic!("missing element {key}")).0
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        // Let geometry springs land so presented rects reflect the settled customiser.
        rt.frame(0.35);
        rt.frame(1.0 / 60.0);
    }

    fn click_at(rt: &mut rune::Runtime<App>, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn click_key(rt: &mut rune::Runtime<App>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element {key}"));
        click_at(rt, x, y);
    }

    fn assert_more_fits(rt: &rune::Runtime<App>, ctx: &str) {
        let more = rect(rt, "more");
        let w = rt.state.canvas[0];
        assert!(more[0] >= -0.5 && more[0] + more[2] <= w + 0.5, "{ctx}: more overflows the toolbar ({more:?}, canvas {w})");
        let group = rect(rt, "tool-group");
        assert!(group[0] >= -0.5 && group[0] + group[2] <= w + 0.5, "{ctx}: tool group overflows the toolbar ({group:?}, canvas {w})");
    }

    fn assert_no_overlap(mut rects: Vec<[f32; 4]>, ctx: &str) {
        rects.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap());
        for pair in rects.windows(2) {
            assert!(
                pair[0][0] + pair[0][2] <= pair[1][0] + 0.5,
                "{ctx}: tiles overlap: {:?} and {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    fn assert_custom_labels(rt: &rune::Runtime<App>, expected: &[&str], ctx: &str) {
        let texts = visible_texts_in(rt, "tool-group");
        assert_eq!(texts, expected, "{ctx}: customised row labels");
        let read = rect(rt, "reading-toggle");
        assert!(read[2] > 29.0, "{ctx}: Read should show its words ({read:?})");
        assert_eq!(visible_texts_in(rt, "reading-toggle"), vec!["Read"], "{ctx}: Read label text");
        let ids = list(&rt.state);
        let mut rects = Vec::new();
        for (id, _) in ids.iter().zip(expected) {
            let r = rect(rt, &format!("tile-{id}"));
            assert!(r[2] > 28.0, "{ctx}: labelled tile {id} should be wider than 28 pt ({r:?})");
            rects.push(r);
        }
        assert_no_overlap(rects, ctx);
        assert_more_fits(rt, ctx);
    }

    fn assert_custom_icon_only(rt: &rune::Runtime<App>, ctx: &str) {
        assert!(visible_texts_in(rt, "tool-group").is_empty(), "{ctx}: customised row should have no visible labels");
        let read = rect(rt, "reading-toggle");
        assert!(read[2] <= 29.0, "{ctx}: Read should be icon-only ({read:?})");
        assert!(visible_texts_in(rt, "reading-toggle").is_empty(), "{ctx}: Read should have no visible label");
        for id in list(&rt.state) {
            let r = rect(rt, &format!("tile-{id}"));
            assert!(
                (r[2] - 28.0).abs() <= 0.5 && (r[3] - 28.0).abs() <= 0.5,
                "{ctx}: icon-only tile {id} should be a 28x28 square ({r:?})"
            );
        }
        assert_more_fits(rt, ctx);
    }

    fn normal_tool_rect(rt: &rune::Runtime<App>, id: &str) -> [f32; 4] {
        let wrap = format!("tool-wrap-{id}");
        if rt.presented(&wrap).is_some() { rect(rt, &wrap) } else { rect(rt, &format!("tool-{id}")) }
    }

    fn assert_normal_labels(rt: &rune::Runtime<App>, expected: &[&str], ctx: &str) {
        assert_eq!(visible_texts_in(rt, "tool-group"), expected, "{ctx}: normal toolbar labels");
        let read = rect(rt, "reading-toggle");
        assert!(read[2] > 29.0, "{ctx}: Read should show its words ({read:?})");
        assert_eq!(visible_texts_in(rt, "reading-toggle"), vec!["Read"], "{ctx}: Read label text");
        let ids = list(&rt.state);
        let mut rects = Vec::new();
        for id in &ids {
            let r = normal_tool_rect(rt, id);
            assert!(r[2] > 28.0, "{ctx}: tool {id} should show its label ({r:?})");
            rects.push(r);
        }
        assert_no_overlap(rects, ctx);
        assert_more_fits(rt, ctx);
    }

    fn assert_normal_icon_only(rt: &rune::Runtime<App>, ctx: &str) {
        assert!(visible_texts_in(rt, "tool-group").is_empty(), "{ctx}: normal toolbar should have no visible labels");
        let read = rect(rt, "reading-toggle");
        assert!(read[2] <= 29.0, "{ctx}: Read should be icon-only ({read:?})");
        assert!(visible_texts_in(rt, "reading-toggle").is_empty(), "{ctx}: Read should have no visible label");
        for id in list(&rt.state) {
            let r = rect(rt, &format!("tool-{id}"));
            assert!(r[2] <= 29.0, "{ctx}: tool {id} should be an icon-only button ({r:?})");
        }
        assert_more_fits(rt, ctx);
    }

    fn drag_from_to(rt: &mut rune::Runtime<App>, start: [f32; 2], end: [f32; 2], steps: usize, during: impl FnOnce(&rune::Runtime<App>)) {
        rt.pointer_move(start[0], start[1]);
        rt.pointer_down(start[0], start[1]);
        rt.frame(1.0 / 60.0);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            rt.pointer_move(start[0] + (end[0] - start[0]) * t, start[1] + (end[1] - start[1]) * t);
            rt.frame(1.0 / 60.0);
        }
        rt.frame(1.0 / 60.0);
        during(rt);
        rt.pointer_up(end[0], end[1]);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        rt.frame(1.0 / 60.0);
    }

    fn edge_toward(rect: [f32; 4], toward_x: f32) -> [f32; 2] {
        let x = if toward_x > rect[0] + rect[2] * 0.5 { rect[0] + rect[2] - 3.0 } else { rect[0] + 3.0 };
        [x, rect[1] + rect[3] * 0.5]
    }

    fn toolbar_empty_point(rt: &rune::Runtime<App>) -> [f32; 2] {
        let row = rect(rt, "toolbar-row");
        let group = rect(rt, "tool-group");
        let left_end = rect(rt, "reading-toggle");
        let right_start = rect(rt, "page-layout");
        let left_gap = group[0] - (left_end[0] + left_end[2]);
        let right_gap = right_start[0] - (group[0] + group[2]);
        let y = row[1] + row[3] * 0.5;
        if left_gap >= right_gap {
            assert!(left_gap > 8.0, "no empty toolbar space left of the group: {left_gap}");
            [(left_end[0] + left_end[2] + group[0]) * 0.5, y]
        } else {
            assert!(right_gap > 8.0, "no empty toolbar space right of the group: {right_gap}");
            [(group[0] + group[2] + right_start[0]) * 0.5, y]
        }
    }

    fn open_context(rt: &mut rune::Runtime<App>) {
        let p = toolbar_empty_point(rt);
        rt.pointer_move(p[0], p[1]);
        rt.secondary_down(p[0], p[1]);
        rt.secondary_up(p[0], p[1]);
        settle(rt);
        assert_eq!(
            rt.state.own_menu.as_ref().expect("toolbar context menu").item_ids(),
            ["customize", "labels", "large-icons"],
            "right-click on empty toolbar space should open the toolbar context menu"
        );
    }

    #[test]
    fn split_tools_fit_as_pairs_in_both_directions() {
        crate::config::with_test("", || {
            for rtl in [false, true] {
                for (width, large, icons) in [
                    (1800.0, true, false), (1440.0, false, false), (1280.0, false, false),
                    (1440.0, true, false), (1440.0, true, true), (1280.0, true, false),
                    (900.0, false, false), (900.0, true, false),
                    (884.0, true, false), (360.0, true, false), (360.0, false, false),
                    (344.0, true, false), (344.0, false, false),
                ] {
                    let mut app = test_app([width, 800.0], 3, 1.0);
                    app.large_icons = large;
                    app.hide_labels = icons;
                    let view = if rtl { toolbar_view_rtl } else { toolbar_view };
                    let mut rt = rune::Runtime::new(app, view, (width, 800.0), rune::Env::new(false, 1.0));
                    settle(&mut rt);
                    let k = crate::chrome::toolbar_kit(false, large);
                    let words = labels(&rt.state, k);
                    let ctx = format!("{width} pt, large={large}, icons={icons}, rtl={rtl}");
                    let mut rects = Vec::new();
                    for &id in DEFAULT {
                        let Some((main, _)) = rt.presented(&format!("tool-{id}")) else { break };
                        let r = normal_tool_rect(&rt, id);
                        let expected = tool_w(k, commands::tool(id).unwrap(), words);
                        assert!((r[2] - expected).abs() < 0.05, "{ctx}: {id} width {:?}, expected {expected}", r);
                        if !matches!(id, "note" | "edit-text") {
                            let arrow = rect(&rt, &format!("{id}-arrow"));
                            let (a, b) = if rtl { (arrow, main) } else { (main, arrow) };
                            assert!((a[0] + a[2] - b[0]).abs() < 0.01, "{ctx}: {id} seam {a:?} {b:?}");
                            assert!((16.0..=20.0).contains(&arrow[2]));
                            assert_eq!(main[3], arrow[3]);
                        }
                        rects.push(r);
                    }
                    if width >= 1440.0 {
                        assert_eq!(words, !icons && (!large || width >= 1800.0), "{ctx}");
                        assert_eq!(rects.len(), DEFAULT.len(), "{ctx}");
                    }
                    if (884.0..=900.0).contains(&width) {
                        assert!(!words && rt.find("tool-draw").is_some(), "{ctx}");
                    }
                    if width <= 360.0 {
                        // A 360 pt frame can fit one complete pair. A 360 pt window has
                        // only 344 pt inside its insets and sends all tools to More.
                        assert_eq!(rects.len(), usize::from(width == 360.0 && !large), "{ctx}");
                    }
                    rects.sort_by(|a, b| a[0].total_cmp(&b[0]));
                    for ab in rects.windows(2) {
                        let gap = ab[1][0] - ab[0][0] - ab[0][2];
                        assert!((4.0..=6.0).contains(&gap), "{ctx}: {gap} pt between tools");
                    }
                    for key in ["sidebar", "page", "reading-toggle", "page-layout", "zoom", "more"] {
                        if let Some((r, _)) = rt.presented(key) {
                            rects.push(r);
                        }
                    }
                    assert_no_overlap(rects, &ctx);
                    assert_more_fits(&rt, &ctx);
                }
            }
        });
    }

    #[test]
    fn split_arrow_outer_slop_keeps_main_clicks_and_audit_clean() {
        crate::config::with_test("", || {
            let mut rt = rune::Runtime::new(test_app([1200.0, 800.0], 3, 1.0), toolbar_view, (1200.0, 800.0), rune::Env::new(false, 1.0));
            settle(&mut rt);
            let issues = rt.a11y_audit();
            assert!(issues.is_empty(), "toolbar audit defects: {issues:?}");
            let main = rect(&rt, "tool-highlight");
            click_at(&mut rt, main[0] + main[2] - 2.0, main[1] + main[3] * 0.5);
            assert!(pressed(&rt.state, "highlight"), "rightmost 2 pt of the main split button belongs to main");
            assert_eq!(rt.state.custom.menu, None, "the arrow menu did not open");
        });
    }

    #[test]
    fn reset_restores_all_three_marks_together() {
        crate::config::with_test("", || {
            let mut rt = rune::Runtime::new(custom_app([1440.0, 800.0], 3, 1.0), toolbar_view, (1440.0, 800.0), rune::Env::new(false, 1.0));
            rt.update(|s, _| customize(s));
            settle(&mut rt);
            click_key(&mut rt, "tools-reset");
            assert_custom_labels(&rt, &["Highlight", "Underline", "Strike-through", "Note", "Draw", "Edit", "Add text", "Sign", "Stamp"], "reset");
            click_key(&mut rt, "tools-done");
            assert_normal_labels(&rt, &["Highlight", "Underline", "Strike-through", "Note", "Draw", "Edit", "Add text", "Sign", "Stamp"], "reset");
        });
    }

    /// #926: customising the toolbar with Show tool labels checked must show each tool's words
    /// live, agree with Read, fit the toolbar, and restore them when toggled from the sheet or
    /// the context menu.
    #[test]
    fn customizer_shows_and_toggles_tool_labels_live() {
        crate::config::with_test("", || {
            let mut rt = rune::Runtime::new(custom_app([1446.0, 910.0], 869, 1.48), toolbar_view, (1462.0, 910.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            assert!(!rt.state.hide_labels);
            rt.update(|s, _| customize(s));
            settle(&mut rt);
            assert!(rt.state.custom.open);

            // Seven customised tools with Show tool labels checked: every word shows, wider than 28 pt,
            // non-overlapping, and more stays inside the toolbar.
            assert_custom_labels(&rt, &SEVEN, "1462x910 labels on");

            // Toggle labels off from the sheet: both Read and the group drop their words at once.
            click_key(&mut rt, "tools-labels");
            assert!(rt.state.hide_labels);
            assert_eq!(crate::config::switch("toolbar.labels"), Some(false));
            assert_custom_icon_only(&rt, "1462x910 labels off");
            assert_eq!(list(&rt.state), CUSTOM, "toggling labels must not change the tools");

            // Toggle them back on: both restore immediately and the setting clears.
            click_key(&mut rt, "tools-labels");
            assert!(!rt.state.hide_labels);
            assert_eq!(crate::config::switch("toolbar.labels"), None);
            assert_custom_labels(&rt, &SEVEN, "1462x910 labels on again");

            // Large icons with labels on: 44 pt tall tiles keep their words and fit.
            click_key(&mut rt, "tools-large-icons");
            assert!(rt.state.large_icons);
            assert_eq!(crate::config::switch("toolbar.large-icons"), Some(true));
            assert_custom_labels(&rt, &SEVEN, "large icons labels on");
            for id in list(&rt.state) {
                let r = rect(&rt, &format!("tile-{id}"));
                assert!(
                    (r[3] - crate::chrome::TOOLBAR_BTN_LARGE).abs() <= 0.5,
                    "large labelled tile {id} should be 44 pt tall ({r:?})"
                );
            }
            click_key(&mut rt, "tools-large-icons");
            assert!(!rt.state.large_icons);
            assert_eq!(crate::config::switch("toolbar.large-icons"), None);
            assert_custom_labels(&rt, &SEVEN, "1462x910 labels on after large off");

            // Narrow 1012 pt window (1280 with a 260 pt sidebar): 7 tools drop their words, Read
            // agrees, and more does not overflow. With 2 tools left, labels come back immediately.
            let mut narrow = rune::Runtime::new(custom_app([1012.0, 800.0], 869, 1.48), toolbar_view, (1012.0, 800.0), rune::Env::new(false, 1.0));
            narrow.frame(0.0);
            narrow.update(|s, _| customize(s));
            settle(&mut narrow);
            assert!(narrow.state.custom.open);
            assert_custom_icon_only(&narrow, "1012x800 seven tools");
            narrow.update(|s, _| s.tool_ids = Some(vec!["highlight".into(), "note".into()]));
            settle(&mut narrow);
            assert_eq!(visible_texts_in(&narrow, "tool-group"), ["Highlight", "Note"]);
            assert_custom_labels(&narrow, &["Highlight", "Note"], "1012x800 two tools");

            // Close Customize toolbar and toggle Show tool labels from the right-click menu:
            // the normal toolbar (group and Read together) follows each toggle.
            click_key(&mut narrow, "tools-done");
            assert!(!narrow.state.custom.open);
            assert_normal_labels(&narrow, &["Highlight", "Note"], "normal toolbar labels on");
            open_context(&mut narrow);
            click_key(&mut narrow, "own-menu-labels");
            assert!(narrow.state.hide_labels);
            assert_eq!(crate::config::switch("toolbar.labels"), Some(false));
            assert_normal_icon_only(&narrow, "normal toolbar labels off");
            open_context(&mut narrow);
            click_key(&mut narrow, "own-menu-labels");
            assert!(!narrow.state.hide_labels);
            assert_eq!(crate::config::switch("toolbar.labels"), None);
            assert_normal_labels(&narrow, &["Highlight", "Note"], "normal toolbar labels back on");
        });
    }

    /// Drag-reorders, grid inserts, trash and grid removals all hit-test variable-width tiles in
    /// LTR, icon-only, large labelled and RTL presentations, with the drag overlay mounted.
    #[test]
    fn customizer_drag_reorder_add_and_remove_with_labels_and_rtl() {
        crate::config::with_test("", || {
            let mut rt = rune::Runtime::new(custom_app([1446.0, 910.0], 3, 1.0), toolbar_view, (1462.0, 910.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            rt.update(|s, _| customize(s));
            settle(&mut rt);

            // Labels on, default icons, LTR: grab Highlight near its right edge and drag it past
            // Note; the wide labelled overlay must follow and the order must swap exactly.
            let h = rect(&rt, "tile-highlight");
            let n = rect(&rt, "tile-note");
            let start = edge_toward(h, n[0] + n[2] * 0.5);
            let end = [n[0] + n[2] * 0.5, n[1] + n[3] * 0.5];
            drag_from_to(&mut rt, start, end, 10, |rt| {
                let overlay = rect(rt, "tool-drag");
                assert!(overlay[2] > 28.0, "labelled drag overlay should be wide ({overlay:?})");
                assert!(visible_texts_in(rt, "tool-drag").iter().any(|t| t == "Highlight"), "labelled drag overlay should show its label");
                assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(1));
            });
            assert_eq!(list(&rt.state), ["note", "highlight", "draw", "edit-text", "text-box", "sign", "stamps"]);

            // Drag a tool from the grid into the middle of the labelled row.
            let grid_tile = rect(&rt, "grid-underline");
            let draw = rect(&rt, "tile-draw");
            drag_from_to(
                &mut rt,
                [grid_tile[0] + grid_tile[2] * 0.5, grid_tile[1] + grid_tile[3] * 0.5],
                [draw[0] + draw[2] * 0.5, draw[1] + draw[3] * 0.5],
                12,
                |rt| {
                    assert!(rt.presented("tool-drag").is_some(), "grid drag overlay should mount");
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(2));
                },
            );
            assert_eq!(list(&rt.state), ["note", "highlight", "underline", "draw", "edit-text", "text-box", "sign", "stamps"]);

            // Drag a labelled tool out past THRESHOLD (not over the grid) to Trash: the overlay
            // shows and turns into the trash while staying under the pointer, and release removes it.
            let u = rect(&rt, "tile-underline");
            let start = [u[0] + u[2] - 3.0, u[1] + u[3] * 0.5];
            let end = [start[0], u[1] - 60.0];
            drag_from_to(&mut rt, start, end, 10, |rt| {
                assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Trash);
                let overlay = rect(rt, "tool-drag");
                assert!(overlay[2] <= 28.5 && overlay[3] <= 28.5, "trash overlay should be a 28 pt square ({overlay:?})");
                assert!(start[0] >= overlay[0] - 0.5 && start[0] <= overlay[0] + overlay[2] + 0.5, "trash overlay should stay under the pointer ({overlay:?}, pointer {})", start[0]);
                assert!(overlay[0] >= u[0] - 0.5 && overlay[0] + overlay[2] <= u[0] + u[2] + 0.5, "trash overlay should stay within the wide tile ({overlay:?}, tile {u:?})");
            });
            assert_eq!(list(&rt.state), ["note", "highlight", "draw", "edit-text", "text-box", "sign", "stamps"]);

            // Drag a labelled tool down into the grid to remove it.
            let s = rect(&rt, "tile-sign");
            let grid = rect(&rt, "tools-grid");
            drag_from_to(
                &mut rt,
                [s[0] + s[2] * 0.5, s[1] + s[3] * 0.5],
                [grid[0] + grid[2] * 0.5, grid[1] + grid[3] * 0.5],
                12,
                |rt| {
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Grid);
                    assert!(rt.presented("tool-drag").is_some(), "grid removal overlay should mount");
                },
            );
            assert_eq!(list(&rt.state), ["note", "highlight", "draw", "edit-text", "text-box", "stamps"]);

            // Labels off (icon-only): the same reorder, grid insert and trash removal hit-test
            // exactly on 28 pt squares.
            click_key(&mut rt, "tools-labels");
            assert!(rt.state.hide_labels);
            assert_eq!(crate::config::switch("toolbar.labels"), Some(false));
            assert_custom_icon_only(&rt, "icon-only customiser");

            let first = rect(&rt, "tile-note");
            let second = rect(&rt, "tile-highlight");
            drag_from_to(
                &mut rt,
                [first[0] + first[2] * 0.5, first[1] + first[3] * 0.5],
                [second[0] + second[2] * 0.5, second[1] + second[3] * 0.5],
                10,
                |rt| {
                    let overlay = rect(rt, "tool-drag");
                    assert!(overlay[2] <= 28.5 && overlay[3] <= 28.5, "icon-only overlay should be 28 pt ({overlay:?})");
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(1));
                },
            );
            assert_eq!(list(&rt.state), ["highlight", "note", "draw", "edit-text", "text-box", "stamps"]);

            let grid_tile = rect(&rt, "grid-underline");
            let draw = rect(&rt, "tile-draw");
            drag_from_to(
                &mut rt,
                [grid_tile[0] + grid_tile[2] * 0.5, grid_tile[1] + grid_tile[3] * 0.5],
                [draw[0] + draw[2] * 0.5, draw[1] + draw[3] * 0.5],
                12,
                |rt| assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(2)),
            );
            assert_eq!(list(&rt.state), ["highlight", "note", "underline", "draw", "edit-text", "text-box", "stamps"]);

            let u = rect(&rt, "tile-underline");
            let start = [u[0] + u[2] * 0.5, u[1] + u[3] * 0.5];
            drag_from_to(&mut rt, start, [start[0], u[1] - 60.0], 10, |rt| {
                assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Trash);
                assert!(rt.presented("tool-drag").is_some(), "icon-only trash overlay should mount");
            });
            assert_eq!(list(&rt.state), ["highlight", "note", "draw", "edit-text", "text-box", "stamps"]);

            // Large icons with labels on: variable-width 44 pt tall tiles reorder cleanly too.
            click_key(&mut rt, "tools-labels");
            click_key(&mut rt, "tools-large-icons");
            assert!(!rt.state.hide_labels && rt.state.large_icons);
            assert_custom_labels(&rt, &["Highlight", "Note", "Draw", "Edit", "Add text", "Stamp"], "large labelled customiser before drag");
            let h = rect(&rt, "tile-highlight");
            let n = rect(&rt, "tile-note");
            assert!((h[3] - crate::chrome::TOOLBAR_BTN_LARGE).abs() <= 0.5, "large tile height {h:?}");
            let start = edge_toward(h, n[0] + n[2] * 0.5);
            let end = [n[0] + n[2] * 0.5, n[1] + n[3] * 0.5];
            drag_from_to(&mut rt, start, end, 12, |rt| {
                let overlay = rect(rt, "tool-drag");
                assert!(overlay[2] > 28.0 && (overlay[3] - crate::chrome::TOOLBAR_BTN_LARGE).abs() <= 0.5, "large labelled overlay {overlay:?}");
                assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(1));
            });
            assert_eq!(list(&rt.state), ["note", "highlight", "draw", "edit-text", "text-box", "stamps"]);
            click_key(&mut rt, "tools-large-icons");
            assert!(!rt.state.large_icons);

            // Right-to-left: all labels show without overlap, more stays inside, and dragging
            // Highlight past Note (leftward, the row's reading direction) reorders cleanly.
            crate::config::with_test("", || {
                let mut rtl = rune::Runtime::new(custom_app([1446.0, 910.0], 3, 1.0), toolbar_view_rtl, (1462.0, 910.0), rune::Env::new(false, 1.0));
                rtl.frame(0.0);
                rtl.update(|s, _| customize(s));
                settle(&mut rtl);
                assert!(!rtl.state.large_icons && !rtl.state.hide_labels);
                assert_custom_labels(&rtl, &SEVEN, "RTL labelled customiser");
                let h = rect(&rtl, "tile-highlight");
                let n = rect(&rtl, "tile-note");
                assert!(h[0] > n[0], "RTL should place Highlight on the right of Note ({h:?}, {n:?})");
                let start = edge_toward(h, n[0] + n[2] * 0.5);
                let end = [n[0] + n[2] * 0.5, n[1] + n[3] * 0.5];
                drag_from_to(&mut rtl, start, end, 12, |rt| {
                    let overlay = rect(rt, "tool-drag");
                    assert!(overlay[2] > 28.0, "RTL labelled drag overlay should be wide ({overlay:?})");
                    assert!(visible_texts_in(rt, "tool-drag").iter().any(|t| t == "Highlight"), "RTL drag overlay should show its label");
                    assert!(
                        (overlay[0] - (h[0] + (end[0] - start[0]))).abs() <= 1.0,
                        "RTL drag overlay should track the dragged tile, not be mirrored ({overlay:?}, tile {h:?}, expected x {})",
                        h[0] + (end[0] - start[0])
                    );
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(1));
                });
                assert_eq!(list(&rtl.state), ["note", "highlight", "draw", "edit-text", "text-box", "sign", "stamps"]);

                // RTL grid-to-row insertion: the overlay tracks the dragged grid tile's square and
                // the tool lands at the hovered row index.
                let grid_tile = rect(&rtl, "grid-underline");
                let draw = rect(&rtl, "tile-draw");
                let grid_start = [grid_tile[0] + grid_tile[2] * 0.5, grid_tile[1] + grid_tile[3] * 0.5];
                let grid_end = [draw[0] + draw[2] * 0.5, draw[1] + draw[3] * 0.5];
                drag_from_to(&mut rtl, grid_start, grid_end, 12, |rt| {
                    let overlay = rect(rt, "tool-drag");
                    let expected = grid_tile[0] + (TILE_W - BUTTON) / 2.0 + (grid_end[0] - grid_start[0]);
                    assert!(
                        (overlay[0] - expected).abs() <= 1.0,
                        "RTL grid drag overlay should track the grid tile's square ({overlay:?}, expected x {expected})"
                    );
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(2));
                });
                assert_eq!(list(&rtl.state), ["note", "highlight", "underline", "draw", "edit-text", "text-box", "sign", "stamps"]);

                // RTL trash removal: the trash overlay stays within the wide tile's physical
                // extent under the pointer and release removes the tool.
                let sign = rect(&rtl, "tile-sign");
                let start = [sign[0] + sign[2] - 3.0, sign[1] + sign[3] * 0.5];
                let end = [start[0], sign[1] - 60.0];
                drag_from_to(&mut rtl, start, end, 10, |rt| {
                    assert_eq!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Trash);
                    let overlay = rect(rt, "tool-drag");
                    assert!(overlay[2] <= 28.5 && overlay[3] <= 28.5, "RTL trash overlay should be 28 pt ({overlay:?})");
                    assert!(start[0] >= overlay[0] - 0.5 && start[0] <= overlay[0] + overlay[2] + 0.5, "RTL trash overlay should stay under the pointer ({overlay:?}, pointer {})", start[0]);
                    assert!(overlay[0] >= sign[0] - 0.5 && overlay[0] + overlay[2] <= sign[0] + sign[2] + 0.5, "RTL trash overlay should stay within the wide tile ({overlay:?}, tile {sign:?})");
                });
                assert_eq!(list(&rtl.state), ["note", "highlight", "underline", "draw", "edit-text", "text-box", "stamps"]);
            });
        });
    }

    /// At 1180 pt (canvas 1164) the seven saved tools fit labelled in the customised row; hovering a
    /// wide grid tool over it must not overflow more or clip Read, and dropping must stay clean.
    #[test]
    fn customizer_wide_grid_drag_keeps_row_from_overflowing() {
        crate::config::with_test("", || {
            let mut rt = rune::Runtime::new(custom_app([1164.0, 800.0], 3, 1.0), toolbar_view, (1180.0, 800.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            rt.update(|s, _| customize(s));
            settle(&mut rt);
            assert!(!rt.state.hide_labels);
            assert_custom_labels(&rt, &SEVEN, "1180 pt labelled customiser");

            let grid_tile = rect(&rt, "grid-check-accessibility");
            let draw = rect(&rt, "tile-draw");
            let start = [grid_tile[0] + grid_tile[2] * 0.5, grid_tile[1] + grid_tile[3] * 0.5];
            let end = [draw[0] + draw[2] * 0.5, draw[1] + draw[3] * 0.5];
            drag_from_to(&mut rt, start, end, 12, |rt| {
                assert!(matches!(rt.state.custom.drag.as_ref().unwrap().zone, Zone::Row(_)), "wide grid tool should hover over the row");
                assert_more_fits(rt, "wide grid drag");
                let read = rect(rt, "reading-toggle");
                let group = rect(rt, "tool-group");
                assert!(read[0] >= 0.0, "wide grid drag: Read clipped at the window edge ({read:?})");
                assert!(read[0] + read[2] <= group[0], "wide grid drag: Read clipped by the group ({read:?}, group {group:?})");
            });
            let ids = list(&rt.state);
            assert!(ids.contains(&"check-accessibility"), "wide grid drag should insert the tool ({ids:?})");
            assert_more_fits(&rt, "wide grid drag after drop");
            let read = rect(&rt, "reading-toggle");
            let group = rect(&rt, "tool-group");
            assert!(read[0] >= 0.0, "wide grid drop: Read clipped at the window edge ({read:?})");
            assert!(read[0] + read[2] <= group[0], "wide grid drop: Read clipped by the group ({read:?}, group {group:?})");
            let mut rects = Vec::new();
            for id in &ids {
                let r = rect(&rt, &format!("tile-{id}"));
                assert!(r[0] >= -0.5 && r[0] + r[2] <= rt.state.canvas[0] + 0.5, "wide grid drop: tile {id} overflows the toolbar ({r:?})");
                rects.push(r);
            }
            assert_no_overlap(rects, "wide grid drop");
        });
    }

    fn three_chapter_epub() -> Vec<u8> {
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
    <dc:title>Toolbar Stability Book</dc:title>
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
<body><h1>Chapter {n}</h1><p>Paragraph one of chapter {n}.</p></body></html>"#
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
        reader_export::images::bundle_zip(&entries).expect("bundle epub")
    }

    fn epub_app(canvas: [f32; 2], tool_ids: &[&str]) -> App {
        let doc = reader_core::Document::from_bytes_named(three_chapter_epub(), Some("book.epub"), None).expect("open epub");
        assert!(!doc.is_editable() && !doc.is_pdf(), "EPUB fixture must be read-only and non-PDF");
        let n = doc.page_count();
        assert!(n >= 3, "EPUB fixture should have at least 3 pages, got {n}");
        let sizes = std::sync::Arc::new((0..n).map(|p| doc.page_size(p).unwrap_or(reader_core::Size::new(600.0, 800.0))).collect::<Vec<_>>());
        let mut app = crate::app::init();
        app.viewport = [canvas[0], canvas[1] - 200.0];
        app.canvas = canvas;
        app.scale = 1.0;
        app.sidebar = false;
        app.tool_ids = Some(tool_ids.iter().map(|id| (*id).to_string()).collect());
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("book.epub"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn element_disabled(rt: &rune::Runtime<App>, key: &str) -> bool {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .disabled
    }

    /// Refs #1217: on a read-only document (EPUB), edit-only and PDF-only tools stay hidden from
    /// the live toolbar, while applicable non-edit tools like Back and Forward stay mounted in
    /// place (disabled when unavailable) so navigating never shifts the toolbar horizontally.
    #[test]
    fn readonly_toolbar_keeps_disabled_nav_tools_in_place() {
        crate::config::with_test("", || {
            let custom = ["highlight", "back", "forward", "print", "properties", "convert-to-pdf"];
            let mut expected = vec!["back", "forward", "convert-to-pdf"];
            if commands::built("print") {
                expected.insert(2, "print");
            }
            for (hide_labels, large_icons, rtl) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
                let mut app = epub_app([1280.0, 800.0], &custom);
                app.hide_labels = hide_labels;
                app.large_icons = large_icons;
                let view = if rtl { toolbar_view_rtl } else { toolbar_view };
                let mut rt = rune::Runtime::new(app, view, (1280.0, 800.0), rune::Env::new(false, 1.0));
                settle(&mut rt);

                let ctx = format!("hide_labels={hide_labels}, large_icons={large_icons}, rtl={rtl}");
                for c in all_tools() {
                    let id = c.id();
                    let expected_applicable = if matches!(id, "back" | "forward") { true } else { c.is_enabled(&rt.state) };
                    assert_eq!(c.applies_to_document(&rt.state), expected_applicable, "{ctx}: read-only applicability mismatch for tool {id}");
                }
                assert!(rt.presented("tool-highlight").is_none(), "{ctx}: edit tool leaked onto EPUB toolbar");
                assert!(rt.presented("tool-properties").is_none(), "{ctx}: PDF-only tool leaked onto EPUB toolbar");
                for &id in &expected {
                    assert!(rt.presented(&format!("tool-{id}")).is_some(), "{ctx}: {id} missing on EPUB toolbar");
                }
                assert!(element_disabled(&rt, "tool-back"), "{ctx}: Back should start disabled");
                assert!(element_disabled(&rt, "tool-forward"), "{ctx}: Forward should start disabled");
                let baseline: Vec<(&str, [f32; 4])> = expected.iter().map(|&id| (id, rect(&rt, &format!("tool-{id}")))).collect();
                let issues = rt.a11y_audit();
                assert!(issues.is_empty(), "{ctx}: toolbar audit defects: {issues:?}");

                // Clicking disabled Back/Forward is a no-op and keeps the page unchanged.
                click_key(&mut rt, "tool-back");
                click_key(&mut rt, "tool-forward");
                assert_eq!(rt.state.tab().unwrap().view.current_page(rt.state.viewport), 0, "{ctx}: disabled nav button moved page");

                // Jump to page 2: Back enables while Forward remains disabled; nothing shifts.
                rt.update(|s, _| crate::nav::jump(s, |s| s.go_to_page(2, None)));
                settle(&mut rt);
                assert!(!element_disabled(&rt, "tool-back"), "{ctx}: Back should enable after jump");
                assert!(element_disabled(&rt, "tool-forward"), "{ctx}: Forward should stay disabled after jump");
                for &(id, want) in &baseline {
                    let got = rect(&rt, &format!("tool-{id}"));
                    for i in 0..4 {
                        assert!((got[i] - want[i]).abs() < 0.01, "{ctx}: {id} shifted after jump: {want:?} -> {got:?}");
                    }
                }

                // Click Back: Back disables, Forward enables; nothing shifts.
                click_key(&mut rt, "tool-back");
                assert_eq!(rt.state.tab().unwrap().view.current_page(rt.state.viewport), 0, "{ctx}: Back did not return to page 0");
                assert!(element_disabled(&rt, "tool-back"), "{ctx}: Back should disable at history start");
                assert!(!element_disabled(&rt, "tool-forward"), "{ctx}: Forward should enable after Back");
                for &(id, want) in &baseline {
                    let got = rect(&rt, &format!("tool-{id}"));
                    for i in 0..4 {
                        assert!((got[i] - want[i]).abs() < 0.01, "{ctx}: {id} shifted after Back: {want:?} -> {got:?}");
                    }
                }

                // Click Forward: Back enables, Forward disables; nothing shifts.
                click_key(&mut rt, "tool-forward");
                assert_eq!(rt.state.tab().unwrap().view.current_page(rt.state.viewport), 2, "{ctx}: Forward did not return to page 2");
                assert!(!element_disabled(&rt, "tool-back"), "{ctx}: Back should enable after Forward");
                assert!(element_disabled(&rt, "tool-forward"), "{ctx}: Forward should disable at history end");
                for &(id, want) in &baseline {
                    let got = rect(&rt, &format!("tool-{id}"));
                    for i in 0..4 {
                        assert!((got[i] - want[i]).abs() < 0.01, "{ctx}: {id} shifted after Forward: {want:?} -> {got:?}");
                    }
                }

                // Open ⋯ on the EPUB: edit-only document commands stay hidden, Print and Convert stay shown.
                click_key(&mut rt, "more");
                for hidden in ["more-image", "more-measure", "more-reduce", "more-encrypt", "more-flatten-forms-and-markup", "more-replace-pages"] {
                    assert!(rt.presented(hidden).is_none(), "{ctx}: {hidden} leaked into EPUB More menu");
                }
                assert!(rt.presented("more-convert-to-pdf").is_some(), "{ctx}: Convert to PDF missing in EPUB More menu");
                if commands::built("print") {
                    assert!(rt.presented("more-print").is_some(), "{ctx}: Print missing in EPUB More menu");
                }
            }

            // Narrow EPUB toolbar: Back and Forward overflow into ⋯ with disabled state matching history.
            let mut narrow = rune::Runtime::new(epub_app([344.0, 800.0], &custom), toolbar_view, (344.0, 800.0), rune::Env::new(false, 1.0));
            settle(&mut narrow);
            assert!(narrow.presented("tool-back").is_none() && narrow.presented("tool-forward").is_none(), "narrow EPUB should fold tools into More");
            click_key(&mut narrow, "more");
            assert!(element_disabled(&narrow, "more-back"), "overflowed Back should start disabled in More");
            assert!(element_disabled(&narrow, "more-forward"), "overflowed Forward should start disabled in More");
            narrow.update(|s, _| {
                s.custom.menu = None;
                crate::nav::jump(s, |s| s.go_to_page(2, None));
            });
            settle(&mut narrow);
            click_key(&mut narrow, "more");
            assert!(!element_disabled(&narrow, "more-back"), "overflowed Back should enable after jump");
            assert!(element_disabled(&narrow, "more-forward"), "overflowed Forward should stay disabled after jump");
        });
    }
}
