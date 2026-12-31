//! The start screen: the window with no document, and a split's new pane under its chooser.
//! Darkline's stroke, dimmed, over what to do: with no recent files (the browser, which keeps
//! none, always starts so) a card to drop PDFs on over Open…, Scan…, New blank, Merge PDFs…, From
//! images… and Try the sample; with some, their first pages (recents.rs) beside a tile to drop more
//! on. Asked for a tool before there's a PDF (task.rs), the card names that job and the actions are
//! its picker and Cancel. The maker's wordmark at the foot, as About's. The owner's choice of
//! 2026-12-11 (directions A and C): only what works before a PDF is open belongs here.

use crate::app::App;
use crate::brand;
use crate::task::Task;
use reader_i18n::t;
use crate::chrome::TITLE;
use rune::{Color, Cursor, El, Icon, PointerPress, SurfaceFit, Tx, col, el, icon, row, text};
use rune_kit::shell::SidebarRow;
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use rune_theme_opencode::icons as ic;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The sample both phone apps offer (scripts/mobile-sample.sh): 1.6 KB, so the browser carries it too.
const SAMPLE: &[u8] = include_bytes!("../../sample/Sample.pdf");
/// Its file name, wherever it's kept.
const SAMPLE_NAME: &str = "Sample.pdf";
/// The app icon's stroke alone, without its tile (`stroke`).
const ICON_MONO: &str = include_str!("../assets/icon/icon-mono.svg");

/// The stroke's widest, and the room kept beside it.
const STROKE_W: f32 = 520.0;
const STROKE_GAP: f32 = 44.0;
/// The drop card with no recent files.
const DROP: [f32; 2] = [520.0, 212.0];
/// One recent file's card, and the shelf's (the thumbnails' own proportions, `recents::THUMB`).
const ONE: [f32; 2] = [140.0, 181.0];
const SHELF: [f32; 2] = [116.0, 150.0];
const SHELF_GAP: f32 = 24.0;
/// A recent card's hover/focus dismiss button, and its inset from the paper's top-trailing corner.
const REMOVE_SIZE: f32 = 20.0;
const REMOVE_INSET: f32 = 6.0;
/// A waiting tool's words over the recent files, and the room under them.
const HEADLINE_H: f32 = 48.0;
/// The maker's wordmark: its width, its distance from the foot, and the room it takes. It goes
/// in a pane lower than `MAKER_MIN_H` and in a split's pane, where it would crowd what's above.
const MAKER_W: f32 = 68.0;
const MAKER_FOOT: f32 = 18.0;
const MAKER_MIN_H: f32 = 520.0;
/// Room kept at the pane's sides.
const SIDE: f32 = 24.0;

#[derive(Default)]
pub struct Start {
    /// The pointer is on the maker's wordmark: it shows stronger.
    maker_hover: bool,
    /// The tool waiting for a PDF (task.rs).
    pub task: Option<&'static Task>,
    /// Canonicalized path of the built-in sample copy once opened (avoids per-frame disk I/O).
    #[cfg(feature = "fs")]
    sample_path: Option<std::path::PathBuf>,
}

/// The start screen, `top` over it (a split's chooser: the open tabs and This Document).
pub fn view(s: &App, k: &Kit, top: Option<El>) -> El {
    let dark = k.dark;
    let [w, h] = rune::memo::layout_size("empty").unwrap_or(s.viewport);
    let split = top.is_some();
    let content = match s.recent.len() {
        // Files to merge or images are picked, not opened: the recent files have no part in it.
        _ if crate::task::waiting(s).is_some_and(|t| !t.on_document) => fresh(s, k, w, dark),
        0 => fresh(s, k, w, dark),
        _ => match shelf(s, k, w, dark) {
            Some(e) => e,
            None => rows(s, k, w),
        },
    };
    let stroke_w = STROKE_W.min(w - 2.0 * SIDE);
    let stroke_h = stroke_w * STROKE_ASPECT;
    let maker = !split && h >= MAKER_MIN_H && w >= 2.0 * MAKER_W + 2.0 * SIDE;
    let foot = if maker { MAKER_FOOT + MAKER_W * MAKER_ASPECT + MAKER_FOOT } else { 0.0 };
    // The stroke only where it has its room over the rest, which never moves for it.
    let shown = !split && stroke_w >= 160.0 && h - foot >= content_h(s, k, w) + stroke_h + STROKE_GAP + 2.0 * SIDE;
    col()
        .key("empty")
        // The interface's direction (it sits in the pages' viewport, which keeps left to right).
        .dir(crate::i18n::direction())
        .w_full()
        .h_full()
        .px(SIDE)
        .items_center()
        .child(el().grow(1.0))
        .children(top)
        .children(split.then(|| el().h(28.0)))
        .children(shown.then(|| stroke(k, dark, stroke_w)))
        .children(shown.then(|| el().h(STROKE_GAP)))
        .child(content)
        .child(el().grow(1.0))
        .children(maker.then(|| col().items_center().pb(MAKER_FOOT).pt(MAKER_FOOT).child(wordmark(s, k, dark))))
}

/// The heights `view` lays out under the stroke, to tell whether it fits: what `fresh`,
/// `shelf` and `rows` build, near enough.
fn content_h(s: &App, k: &Kit, w: f32) -> f32 {
    let actions = 32.0 * layout_actions(s, k, w).len() as f32 + 8.0;
    let headline = if crate::task::waiting(s).is_some() { HEADLINE_H } else { 0.0 };
    headline + match s.recent.len() {
        0 => DROP[1] + 24.0 + actions,
        1 => 22.0 + ONE[1] + 46.0 + 32.0 + actions,
        n => 22.0 + SHELF[1] + 46.0 + if fit(w, n) < n { 30.0 } else { 0.0 } + 28.0 + actions,
    }
}

// ---- The stroke and the wordmark ----

/// The stroke's height for its width: icon-mono.svg's path spans 272 × 39 of its own units.
const STROKE_ASPECT: f32 = 39.0 / 272.0;
/// The wordmark's (about.rs): 1639 × 719.
const MAKER_ASPECT: f32 = 719.0 / 1639.0;

/// icon-mono.svg's path on a view of its own extent, in the current colour.
fn stroke_icon() -> &'static Icon {
    static ICON: OnceLock<Icon> = OnceLock::new();
    ICON.get_or_init(|| {
        let d = ICON_MONO.split_once(" d=\"").and_then(|(_, rest)| rest.split_once('"')).map_or("", |(d, _)| d);
        Icon::svg("stroke", Box::leak(format!(r#"<svg viewBox="12 82 272 39"><path d="{d}" fill="currentColor"/></svg>"#).into_boxed_str()))
    })
}

/// The stroke, `w` wide, in the ink at a whisper.
fn stroke(k: &Kit, dark: bool, w: f32) -> El {
    let h = (w * STROKE_ASPECT).ceil();
    // Drawn on a square box (an icon's), the art centred in it: lifted by half the difference.
    el().key("stroke").size(w, h).a11y_hidden().child(icon(stroke_icon(), w).color(k.c.text_base.alpha(if dark { 0.06 } else { 0.07 })).absolute(0.0, -(w - h) / 2.0))
}

/// The maker's wordmark, as About's foot has it: dimmed until the pointer's on it; it links to the maker.
fn wordmark(s: &App, k: &Kit, dark: bool) -> El {
    let alpha = if s.start.maker_hover { 0.5 } else if dark { 0.2 } else { 0.26 };
    el().key("maker")
        .size(MAKER_W, (MAKER_W * MAKER_ASPECT).ceil())
        .role("link")
        .label(brand::MAKER)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, 3.0, k.c.border_focus)
        .radius(k.radius.sm)
        .on_hover_change(|s: &mut App, on: bool, _: &mut Tx| s.start.maker_hover = on)
        .on_press(|_: &mut App, tx: &mut Tx| {
            let _ = tx.open_url(brand::MAKER_URL);
        })
        .child(icon(crate::about::wordmark(), MAKER_W).color(k.c.text_base.alpha(alpha)).absolute(0.0, 0.0).a11y_hidden())
}

// ---- No recent files ----

/// The drop card, and the actions under it.
fn fresh(s: &App, k: &Kit, w: f32, dark: bool) -> El {
    let c = &k.c;
    let task = crate::task::waiting(s);
    // Merging and images have a picker of their own: ⌘O would open a PDF instead.
    let hint = match task {
        Some(t) if t.on_document => Some(t::start_or_press(crate::keymap::label("open"))),
        Some(_) => None,
        None => {
            let keys = crate::keymap::label("open");
            if reader_core::FormatRegistry::global().enabled_meta().is_empty() {
                Some(t::start_drop_hint_media(keys))
            } else {
                Some(t::start_drop_hint(keys))
            }
        }
    };
    let card = col()
        .key("drop")
        .size(DROP[0].min(w - 2.0 * SIDE), DROP[1])
        .center()
        .px(SIDE)
        .radius(12.0)
        .border(1.0, if s.drop_hover { c.border_focus } else { c.border_base })
        .border_dash(5.0, 4.0)
        .hover_fill(c.hover)
        .cursor(Cursor::Pointer)
        .focusable(false)
        .on_press(move |s: &mut App, tx: &mut Tx| match task {
            Some(task) => crate::task::choose(s, task, tx),
            None => crate::commands::open_dialog(tx),
        })
        .child(sheets(k, dark))
        .child(el().h(16.0))
        .child(text(task.map_or(t::open_a_pdf(), |t| (t.headline)())).key("start-headline").font(TITLE).color(c.text_base).wrap().align(rune::Align::Center))
        .children(hint.map(|words| text(words).font(k.ty.ui).color(c.text_muted).wrap().align(rune::Align::Center).pt(4.0)));
    col().items_center().child(card).child(el().h(24.0)).child(actions(s, k, w))
}

/// Two sheets of paper, one behind the other.
fn sheets(k: &Kit, dark: bool) -> El {
    let line = |w: f32, y: f32, ink: Color| el().absolute(8.0, y).size(w, 2.0).radius(1.0).fill(ink);
    let grey = Color::BLACK.alpha(0.12);
    let back = el().absolute(0.0, 8.0).size(40.0, 52.0).radius(3.0).fill(if dark { Color::WHITE.alpha(0.28) } else { Color::BLACK.alpha(0.14) }).rotate(-0.12);
    let front = k.elevate(
        el().absolute(22.0, 0.0)
            .size(46.0, 60.0)
            .radius(3.0)
            .fill(Color::WHITE)
            .child(el().absolute(8.0, 10.0).size(22.0, 3.0).radius(1.5).fill(Color::BLACK.alpha(0.7)))
            .child(line(30.0, 19.0, grey))
            .child(line(30.0, 25.0, grey))
            .child(line(22.0, 31.0, grey)),
        &k.elevation.raised,
    );
    el().key("sheets").size(70.0, 64.0).a11y_hidden().child(back).child(front)
}

// ---- Recent files ----

/// What the waiting tool will do, over the recent files (with none, the card says it).
fn headline(s: &App, k: &Kit) -> Option<El> {
    crate::task::waiting(s).map(|t| text((t.headline)()).key("start-headline").font(TITLE).color(k.c.text_base).wrap().align(rune::Align::Center).pb(HEADLINE_H - TITLE.line_height))
}

/// How many of `n` recent files' cards fit `w` beside the drop tile.
fn fit(w: f32, n: usize) -> usize {
    let room = w - 2.0 * SIDE + SHELF_GAP;
    (((room / (SHELF[0] + SHELF_GAP)).floor() as usize).saturating_sub(1)).min(n)
}

/// The recent files' first pages and the drop tile, over the actions; `None` where not even one
/// card fits beside the tile (a narrow pane), for `rows`.
fn shelf(s: &App, k: &Kit, w: f32, dark: bool) -> Option<El> {
    let c = &k.c;
    let one = s.recent.len() == 1;
    let size = if one { ONE } else { SHELF };
    let n = if one { usize::from(2.0 * ONE[0] + SHELF_GAP + 2.0 * SIDE <= w) } else { fit(w, s.recent.len()) };
    if n == 0 {
        return None;
    }
    let cards = s.recent.iter().take(n).enumerate().map(|(i, p)| card(s, k, i, p, size, dark));
    let shelf = row()
        .key("recent")
        .role("list")
        .label(t::recent())
        .gap(SHELF_GAP)
        // Arrows move between the cards as laid out; Tab still visits each.
        .directional_focus()
        .children(cards)
        .child(tile(s, k, size));
    let more = s.recent.len() - n;
    Some(
        col()
            .items_center()
            .children(headline(s, k))
            .child(
                col()
                    .child(text(t::recent()).font(k.ty.small_medium).color(c.text_faint).pb(8.0))
                    .child(shelf),
            )
            .children((more > 0).then(|| text(t::start_more_recent(more as u64)).font(k.ty.small).color(c.text_faint).pt(14.0)))
            .child(el().h(if one { 32.0 } else { 28.0 }))
            .child(actions(s, k, w)),
    )
}

/// A recent file's right-click menu.
fn recent_menu(s: &mut App, path: PathBuf, p: PointerPress) {
    use crate::own_menu::{Item, Rows};
    let rows = Rows::new().item(Item::new("remove", t::mobile_remove_recent()).icon(&ic::TRASH).danger()).done();
    crate::own_menu::open(s, t::recent(), rows, p, move |s, id, _| {
        if id == "remove" {
            crate::recents::remove(s, &path);
        }
    });
}

/// Subtitle line under a recent file's card: omits the folder separator when `folder` is empty
/// (for example a file picked directly in the browser).
fn recent_detail(folder: &str, pages: Option<u32>) -> String {
    match pages {
        Some(n) if folder.is_empty() => t::start_recent_pages_short(n),
        Some(n) => t::start_recent_detail(folder, n),
        None => folder.to_string(),
    }
}

/// A recent file: its first page (plain paper until its thumbnail comes), its name cut in the
/// middle, its folder and pages. A press or Return opens it; a right-click or the corner dismiss
/// button (shown on hover or keyboard focus) removes it from the list.
fn card(s: &App, k: &Kit, i: usize, path: &Path, size: [f32; 2], dark: bool) -> El {
    let c = &k.c;
    // The name without its .pdf, as the page itself says what it is.
    let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = path.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let pages = s.recents.meta.get(path).and_then(|m| m.pages);
    let detail = recent_detail(&folder, pages);
    let heard = match pages {
        Some(n) if folder.is_empty() => t::start_recent_pages(n as u64),
        Some(n) => format!("{folder}, {}", t::start_recent_pages(n as u64)),
        None => folder,
    };
    // White in both appearances, as the pages are; in light a hairline over the page's edge (a
    // border of its own would be under the thumbnail), where white meets the white frame.
    let edge = (!dark).then(|| el().absolute(0.0, 0.0).size(size[0], size[1]).radius(4.0).border(1.0, Color::BLACK.alpha(0.12)));
    let paper = el()
        .key("paper")
        .size(size[0], size[1])
        .radius(4.0)
        .fill(Color::WHITE)
        .clip_rounded(4.0)
        .children(s.recents.thumb(path).map(|px| el().size(size[0], size[1]).pixels_fit(px, SurfaceFit::Fill)))
        .children(edge);
    let (open, menu, remove, remove_menu) = (path.to_path_buf(), path.to_path_buf(), path.to_path_buf(), path.to_path_buf());
    let body = col()
        .key(format!("recent-{i}"))
        .w(size[0])
        .role("button")
        .label(name.clone())
        .description(heard)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 4.0, c.border_focus)
        .radius(6.0)
        .on_press(move |s: &mut App| s.open_path(open.clone()))
        .on_secondary_press(move |s: &mut App, p: PointerPress, _: &mut Tx| recent_menu(s, menu.clone(), p))
        .child(k.elevate(paper, &k.elevation.raised))
        .child(text(name).font(k.ty.small_medium).color(c.text_base).truncate_middle().max_w(size[0]).pt(10.0).a11y_hidden())
        .child(text(detail).font(k.ty.small).color(c.text_faint).truncate_middle().max_w(size[0]).pt(2.0).a11y_hidden());
    // A sibling of the card button (not nested inside it), hidden at rest so the start screen stays
    // calm, revealed on hover or keyboard focus by the wrapper's hover group, and outside `paper`'s
    // clip so its focus ring stays whole. Inset inside the card so arrow-key focus keeps stepping
    // between cards while Tab reaches the button. Rune keeps `group_opacity` targets hit-testable
    // inside their group, so show it at rest when the primary pointer cannot hover (touchscreens).
    // Rune mirrors `absolute` offsets inside `empty`'s RTL direction, so this stays top-trailing.
    let remove_label = t::mobile_remove_recent();
    let rest_opacity = if s.hover_none.get() { 1.0 } else { 0.0 };
    let dismiss = el()
        .key(format!("recent-{i}-remove"))
        .absolute(size[0] - REMOVE_SIZE - REMOVE_INSET, REMOVE_INSET)
        .size(REMOVE_SIZE, REMOVE_SIZE)
        .radius(REMOVE_SIZE / 2.0)
        .center()
        .fill(c.bg_base)
        .hover(c.hover)
        .press(c.pressed)
        .border(1.0, c.border_base)
        .hover_border(c.border_strong)
        .role("button")
        .label(remove_label)
        .help(remove_label)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 2.0, c.border_focus)
        .group_opacity(rest_opacity, 1.0)
        .on_press(move |s: &mut App| crate::recents::remove(s, &remove))
        .on_secondary_press(move |s: &mut App, p: PointerPress, _: &mut Tx| recent_menu(s, remove_menu.clone(), p))
        .child(icon(&ic::CLOSE_SMALL, 14.0).color(c.icon_muted).a11y_hidden());
    col().key(format!("recent-{i}-item")).w(size[0]).hover_group().child(body).child(dismiss)
}

/// Where more PDFs go: a dashed tile beside the cards; a press opens the file dialog.
fn tile(s: &App, k: &Kit, size: [f32; 2]) -> El {
    let c = &k.c;
    let inner = col()
        .size(size[0], size[1])
        .center()
        .gap(8.0)
        .px(12.0)
        .radius(6.0)
        .border(1.0, if s.drop_hover { c.border_focus } else { c.border_base })
        .border_dash(4.0, 3.0)
        .hover_fill(c.hover)
        .child(icon(&ic::DOWNLOAD, 16.0).color(c.icon_muted))
        .child(text(t::start_drop_pdfs()).font(k.ty.small).color(c.text_muted).wrap().align(rune::Align::Center).max_w(size[0] - 24.0));
    col()
        .key("drop-tile")
        .w(size[0])
        .cursor(Cursor::Pointer)
        .focusable(false)
        .on_press(|_: &mut App, tx: &mut Tx| crate::commands::open_dialog(tx))
        .child(inner)
        .child(text(t::start_open_another()).font(k.ty.small_medium).color(c.text_muted).truncate().max_w(size[0]).pt(10.0))
        .child(text(t::start_or_press(crate::keymap::label("open"))).font(k.ty.small).color(c.text_faint).truncate().max_w(size[0]).pt(2.0))
}

/// Where no card fits (a narrow pane): the recent files as rows, under Open…, as before the cards.
fn rows(s: &App, k: &Kit, w: f32) -> El {
    let c = &k.c;
    let list_w = (w - 2.0 * SIDE).clamp(0.0, 360.0);
    let rows = s.recent.iter().enumerate().map(|(i, path)| {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let dir = path.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let (open, menu, remove) = (path.clone(), path.clone(), path.clone());
        let remove_label = t::mobile_remove_recent();
        let dismiss = IconButton::new(&ic::CLOSE_SMALL)
            .control_size(ControlSize::Small)
            .variant(IconButtonVariant::GhostMuted)
            .label(remove_label)
            .help(remove_label)
            .on_press(move |s: &mut App| crate::recents::remove(s, &remove))
            .build(k)
            .key(format!("recent-{i}-remove"))
            .group_opacity(if s.hover_none.get() { 1.0 } else { 0.0 }, 1.0);
        // SidebarRow's `detail` never shrinks or truncates, so a long folder name in a narrow pane
        // would push the dismiss button off-screen; cap and middle-truncate it in `trailing` while
        // keeping `description` for screen readers.
        let folder = (!dir.is_empty()).then(|| text(dir.clone()).font(k.ty.small).color(c.text_faint).truncate_middle().max_w((list_w * 0.35).max(0.0)).a11y_hidden());
        let trailing = row().gap(6.0).center_y().min_w(0.0).children(folder).child(dismiss);
        SidebarRow::new(name)
            .icon(&ic::FILE_DOCUMENT)
            .trailing(trailing)
            .on_select(move |s: &mut App, _tx: &mut Tx| s.open_path(open.clone()))
            .build(k)
            .description(dir)
            .key(format!("recent-{i}"))
            .on_secondary_press(move |s: &mut App, p: PointerPress, _: &mut Tx| recent_menu(s, menu.clone(), p))
    });
    col()
        .w_full()
        .items_center()
        .children(headline(s, k))
        .child(actions(s, k, w))
        .child(el().h(28.0))
        .child(col().key("recent").role("list").label(t::recent()).w_full().max_w(360.0).child(text(t::recent()).font(k.ty.small_medium).color(c.text_faint).px(8.0).pb(4.0)).children(rows))
}

// ---- The actions ----

/// Open…, Scan… (where the build scans), New blank, Merge PDFs…, From images…, and with no recent
/// files Try the sample; while a tool waits, its picker and Cancel: on as few lines as `w` allows.
fn actions(s: &App, k: &Kit, w: f32) -> El {
    let lines = layout_actions(s, k, w).into_iter().map(|line| row().gap(8.0).center_y().children(line.into_iter().map(|a| action(k, a))));
    col().key("actions").items_center().gap(8.0).children(lines)
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    Scan,
    Blank,
    Merge,
    Images,
    Sample,
    /// The picker of the tool that waits, and giving it up.
    Choose(&'static Task),
    Cancel,
}

fn label(a: Action) -> &'static str {
    match a {
        Action::Open => t::open(),
        Action::Scan => t::start_scan(),
        Action::Blank => t::start_new_blank(),
        Action::Merge => t::merge_pdfs(),
        Action::Images => t::start_from_images(),
        Action::Sample => t::start_try_sample(),
        Action::Choose(task) if task.on_document => t::open(),
        Action::Choose(task) => crate::commands::by_id(task.command).map_or(t::open(), |c| c.title()),
        Action::Cancel => t::cancel(),
    }
}

fn wanted(s: &App) -> Vec<Action> {
    if let Some(task) = crate::task::waiting(s) {
        return vec![Action::Choose(task), Action::Cancel];
    }
    let mut all = vec![Action::Open];
    if cfg!(feature = "scanner") {
        all.push(Action::Scan);
    }
    all.push(Action::Blank);
    all.push(Action::Merge);
    all.push(Action::Images);
    if s.recent.is_empty() {
        all.push(Action::Sample);
    }
    all
}

/// The actions in lines that fit `w`, each as wide as its words, its icon and its padding.
fn layout_actions(s: &App, k: &Kit, w: f32) -> Vec<Vec<Action>> {
    let room = w - 2.0 * SIDE;
    let mut lines: Vec<Vec<Action>> = Vec::new();
    let mut used = 0.0;
    for a in wanted(s) {
        let width = rune::text::measure(label(a), &[], k.ty.ui, None).0 + 48.0;
        match lines.last_mut() {
            Some(line) if used + 8.0 + width <= room => {
                line.push(a);
                used += 8.0 + width;
            }
            _ => {
                lines.push(vec![a]);
                used = width;
            }
        }
    }
    lines
}

fn action(k: &Kit, a: Action) -> El {
    let (key, b) = match a {
        Action::Open => ("open", Button::new(label(a)).variant(ButtonVariant::Submit).icon(&ic::FOLDER).on_press(|_: &mut App, tx: &mut Tx| crate::commands::open_dialog(tx))),
        Action::Scan => ("scan", Button::new(label(a)).icon(&crate::tools::SCANNER).on_press(crate::scan::new_document)),
        Action::Blank => ("new-blank", Button::new(label(a)).icon(&crate::tools::BLANK_PAGE).on_press(|s: &mut App| new_blank(s))),
        Action::Merge => ("merge-pdfs", Button::new(label(a)).icon(&crate::toolbox::MERGE).on_press(|s: &mut App, tx: &mut Tx| crate::edit::split_merge::open_merge(s, tx))),
        Action::Images => ("from-images", Button::new(label(a)).icon(&crate::toolbox::FROM_IMAGES).on_press(|s: &mut App, tx: &mut Tx| crate::edit::split_merge::create_from_images(s, tx))),
        Action::Choose(task) => {
            let glyph = crate::commands::by_id(task.command).filter(|_| !task.on_document).and_then(|c| c.tool).map_or(&ic::FOLDER, |(_, i)| i);
            ("task-choose", Button::new(label(a)).variant(ButtonVariant::Submit).icon(glyph).on_press(move |s: &mut App, tx: &mut Tx| crate::task::choose(s, task, tx)))
        }
        Action::Cancel => ("task-cancel", Button::new(label(a)).variant(ButtonVariant::GhostMuted).on_press(crate::task::cancel)),
        Action::Sample => ("sample", Button::new(label(a)).variant(ButtonVariant::GhostMuted).icon(&ic::FILE_DOCUMENT).on_press(|s: &mut App| open_sample(s))),
    };
    b.build(k).key(key)
}

/// New blank: one blank page, A4 or Letter as the person's region uses, in an untitled tab, as a
/// document made from images is (`edit::image_pages::new_document`).
pub fn new_blank(s: &mut App) {
    let made = reader_ops::edit::new_blank(1, paper()).and_then(|d| d.to_bytes(&reader_ops::edit::SaveOptions::default())).map_err(|e| e.to_string()).and_then(|b| untitled_file(s, b));
    let path = match made {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("can't make a blank document: {e}");
            s.edit.error = Some(t::cant_open(t::untitled()));
            return;
        }
    };
    let n = s.tabs.iter().filter(|t| t.edit.untitled).count();
    s.open_path(path);
    if let Some(tab) = s.tab_mut() {
        tab.edit.untitled = true;
        tab.title = if n == 0 { t::untitled().into() } else { t::untitled_n(n + 1) };
    }
}

/// An untitled document's file: under the cache until it's saved, or held by the page in the browser.
fn untitled_file(s: &App, bytes: Vec<u8>) -> Result<PathBuf, String> {
    #[cfg(feature = "fs")]
    {
        let dir = s.dirs.as_ref().map(|d| d.cache().to_path_buf()).unwrap_or_else(std::env::temp_dir).join("untitled");
        // The cache's untitled documents are this user's only.
        reader_core::private::dir(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}-blank-{}.pdf", std::process::id(), s.next_id));
        reader_core::private::write(&path, &bytes).map_err(|e| e.to_string())?;
        Ok(path)
    }
    #[cfg(not(feature = "fs"))]
    {
        let _ = s;
        Ok(crate::files::hold(&format!("{}.pdf", t::untitled()), bytes))
    }
}

/// US Letter where it's the paper sold (most of the Americas, the Philippines), A4 elsewhere, by
/// the region of the person's first language.
fn paper() -> [f64; 2] {
    let langs = reader_i18n::system_languages();
    let region = langs.first().and_then(|tag| tag.split(['-', '_']).skip(1).find(|p| p.len() == 2)).map(|r| r.to_ascii_uppercase());
    match region.as_deref() {
        Some("US" | "CA" | "MX" | "PH" | "CL" | "CO" | "VE" | "GT" | "CR" | "PA" | "PR" | "DO" | "SV" | "NI") => [612.0, 792.0],
        _ => [595.0, 842.0],
    }
}

/// Whether `path` is the built-in sample copy stored in the app's data directory (no disk I/O).
#[cfg(feature = "fs")]
pub(crate) fn is_sample_path(s: &App, path: &std::path::Path) -> bool {
    if s.start.sample_path.as_deref() == Some(path) {
        return true;
    }
    let dir = s.dirs.as_ref().map(|d| d.data().to_path_buf()).unwrap_or_else(std::env::temp_dir).join("sample");
    let sample = dir.join(SAMPLE_NAME);
    if path == sample {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        fn strip(p: &std::path::Path) -> &std::path::Path {
            p.strip_prefix("/private").or_else(|_| p.strip_prefix("/")).unwrap_or(p)
        }
        if strip(path) == strip(&sample) {
            return true;
        }
    }
    #[cfg(windows)]
    if let (Some(a), Some(b)) = (path.to_str(), sample.to_str()) {
        let a = a.strip_prefix(r"\\?\").unwrap_or(a);
        let b = b.strip_prefix(r"\\?\").unwrap_or(b);
        return a.eq_ignore_ascii_case(b);
    }
    false
}

/// Try the sample: the phones' two-page sample, copied once into the app's data where it stays
/// as left (as the phones keep theirs), and opened; in the browser, held by the page.
pub fn open_sample(s: &mut App) {
    #[cfg(feature = "fs")]
    let path = {
        let dir = s.dirs.as_ref().map(|d| d.data().to_path_buf()).unwrap_or_else(std::env::temp_dir).join("sample");
        let path = dir.join(SAMPLE_NAME);
        if !path.exists() && let Err(e) = reader_core::private::dir(&dir).and_then(|_| reader_core::private::write(&path, SAMPLE)) {
            tracing::warn!("can't copy the sample to {}: {e}", path.display());
            s.edit.error = Some(t::cant_open(SAMPLE_NAME));
            return;
        }
        s.start.sample_path = std::fs::canonicalize(&path).ok();
        path
    };
    #[cfg(not(feature = "fs"))]
    let path = crate::files::hold(SAMPLE_NAME, SAMPLE.to_vec());
    s.open_path(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_detail_omits_leading_dot_when_folder_empty() {
        assert_eq!(recent_detail("", Some(2)), "2 pp");
        assert_eq!(recent_detail("Folder", Some(2)), "Folder · 2 pp");
        assert_eq!(recent_detail("", None), "");
        assert_eq!(recent_detail("Folder", None), "Folder");
    }
}