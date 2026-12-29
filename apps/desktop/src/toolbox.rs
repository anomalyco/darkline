//! Every PDF tool in one place, sorted by what it's for: the panel under the toolbar's ⋯ (All
//! tools…), and the Tools menu in ≡ and macOS's menu bar. The tools are commands from the one
//! table (`commands.rs`), so each runs, is named and shows its keys as everywhere else; what can't
//! run now is left out, not greyed (DESIGN.md). The toolbar itself gains no button for it: a
//! person who wants the panel, or any tool in it, there adds it with Customize toolbar….

use crate::app::App;
use crate::commands::{self, Command};
use crate::own_menu::{Item, Row, Rows};
use reader_i18n::t;
use rune::{El, Icon, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Kit, Placement, Popover, ScrollBar};

/// One heading of the panel and the menu, and its tools by command id.
pub struct Group {
    pub id: &'static str,
    pub title: fn() -> &'static str,
    pub tools: &'static [&'static str],
}

/// The tools by what they're for, in the order they read. A command the build leaves out
/// (`commands::Needs`) is skipped.
pub const GROUPS: [Group; 4] = [
    Group {
        id: "tools-organize",
        title: t::tools_organize,
        tools: &["merge-pdfs", "split", "insert", "replace-pages", "extract", "reverse-pages", "crop", "trim-margins", "add-margins", "page-size", "arrange-on-sheets", "make-booklet", "number", "header-footer"],
    },
    Group {
        id: "tools-protect",
        title: t::tools_protect,
        tools: &["reduce", "show-size-breakdown", "save-fast-web-view-copy", "convert-to-greyscale", "flatten-forms-and-markup", "encrypt", "restrict-permissions", "redact", "remove-metadata", "stamp", "remove-watermarks"],
    },
    Group {
        id: "tools-convert",
        title: t::tools_convert,
        tools: &["create-pdf-from-images", "export-word", "export-excel", "export-markdown", "export-text", "export-images", "export-embedded-images", "export-takeoff-csv", "export-markup-summary", "save-as-pdfa", "convert-to-pdf", "recognise-all-pages", "save-searchable-pdf", "print-all-tabs"],
    },
    Group {
        id: "tools-inspect",
        title: t::tools_inspect,
        tools: &["properties", "show-security", "show-fonts", "show-attachments", "show-page-boxes", "show-colour-spaces", "show-annotation-counts", "show-hidden-text", "measure", "markups", "tool-palette", "overlay-with", "check-accessibility", "repair-accessibility"],
    },
];

/// The panel's name among the toolbar's open menus (`tools::Custom::menu`), and its command.
pub const ID: &str = "all-tools";

/// A column's narrowest and widest: a name longer than the widest is cut, whole in its tooltip.
const COL_W: [f32; 2] = [190.0, 300.0];
/// The narrowest the columns are cut to so all four stay side by side.
const FOUR_W: f32 = 230.0;
const COL_GAP: f32 = 12.0;
const PAD: f32 = 8.0;
const ROW_H: f32 = 28.0;

macro_rules! icons {
    ($($name:ident = $id:literal $body:literal;)*) => {
        $(pub static $name: Icon = Icon { name: $id, view: 16.0, body: concat!(r#"<g fill="none" stroke="currentColor" stroke-linejoin="round">"#, $body, "</g>") };)*
    };
}

// The theme lacks these; drawn as tools.rs's are, each what the tool does to a page.
icons! {
    TOOLBOX = "toolbox" r#"<path d="M2.5 5.5H13.5V13.5H2.5V5.5ZM5.5 5.5V3H10.5V5.5M2.5 9H13.5M6.5 8V10M9.5 8V10"/>"#;
    MERGE = "merge-pdfs" r#"<path d="M2.5 2.5H6.5V6.5H2.5V2.5ZM9.5 2.5H13.5V6.5H9.5V2.5ZM5.5 10.5H10.5V13.5H5.5V10.5ZM4.5 6.5V8.5H11.5V6.5M8 8.5V10.5"/>"#;
    FROM_IMAGES = "pdf-from-images" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM3.5 11.5L6.5 8L9 10.5L10.5 9L12.5 11"/><circle cx="9.5" cy="5.5" r="1"/>"#;
    PDFA = "archive-copy" r#"<path d="M2.5 3H13.5V6H2.5V3ZM3.5 6V13H12.5V6M6.5 8.5H9.5"/>"#;
    TO_PDF = "convert-to-pdf" r#"<path d="M4.5 2.5H10.5V13.5H4.5V2.5ZM6.5 5.5H8.5M6.5 8H8.5M6.5 10.5H8.5M11 8H14.5M12.5 6.5L14.5 8L12.5 9.5"/>"#;
    TO_WORD = "export-word" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM5.5 6L6.7 10.5L8 7.5L9.3 10.5L10.5 6"/>"#;
    TO_EXCEL = "export-excel" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM2.5 6.5H13.5M2.5 9.5H13.5M6.5 3.5V12.5"/>"#;
    TO_MARKDOWN = "export-markdown" r#"<path d="M1.5 3.5H14.5V12.5H1.5V3.5ZM4 10V6L6 8.5L8 6V10M11 6V10M9.5 8.5L11 10L12.5 8.5"/>"#;
    TO_TEXT = "export-text" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM5.5 5.5H10.5M5.5 8H10.5M5.5 10.5H8.5"/>"#;
    EMBEDDED_IMAGES = "export-embedded-images" r#"<path d="M13.5 8V2.5H2.5V11.5H7.5M2.5 9.5L5.5 6L8.5 9M9.5 12H14M12 10L14 12L12 14"/>"#;
    PAGE_SIZE = "page-size" r#"<path d="M5.5 2.5H13.5V10.5H5.5V2.5ZM2.5 2.5V10.5M1.5 2.5H3.5M1.5 10.5H3.5M5.5 13.5H13.5M5.5 12.5V14.5M13.5 12.5V14.5"/>"#;
    ADD_MARGINS = "add-margins" r#"<path d="M2.5 2.5H13.5V13.5H2.5V2.5Z"/><path d="M5.5 5.5H10.5V10.5H5.5V5.5Z" stroke-dasharray="1.5 1.5"/>"#;
    TRIM_MARGINS = "trim-margins" r#"<path d="M5.5 5.5H10.5V10.5H5.5V5.5ZM8 1.5V3.5M8 12.5V14.5M1.5 8H3.5M12.5 8H14.5"/>"#;
    SHEETS = "arrange-on-sheets" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM8 3.5V12.5M2.5 8H13.5"/>"#;
    BOOKLET = "booklet" r#"<path d="M8 4.5C6.5 3.5 4.5 3.5 2.5 3.5V12.5C4.5 12.5 6.5 12.5 8 13.5C9.5 12.5 11.5 12.5 13.5 12.5V3.5C11.5 3.5 9.5 3.5 8 4.5ZM8 4.5V13.5"/>"#;
    NO_WATERMARK = "remove-watermarks" r#"<path d="M8 2.5C6 4.8 4 7.2 4 9.5A4 4 0 0 0 12 9.5C12 7.2 10 4.8 8 2.5ZM2.5 13.5L13.5 2.5"/>"#;
    GREYSCALE = "greyscale" r#"<circle cx="8" cy="8" r="5.5"/><path d="M8 2.5A5.5 5.5 0 0 1 8 13.5Z" fill="currentColor"/>"#;
    SIZE_BREAKDOWN = "size-breakdown" r#"<circle cx="8" cy="8" r="5.5"/><path d="M8 2.5V8L12.5 11"/>"#;
    FAST_WEB = "fast-web-view" r#"<path d="M9 2.5L4 9H8L7 13.5L12 7H8L9 2.5Z"/>"#;
    NO_METADATA = "remove-metadata" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM6 6L10 10M10 6L6 10"/>"#;
    FONTS = "fonts" r#"<path d="M3 13L7.5 3H8.5L13 13M4.8 9.5H11.2"/>"#;
    PAGE_BOXES = "page-boxes" r#"<path d="M4.5 4.5H11.5V11.5H4.5V4.5ZM4.5 1.5V3M11.5 1.5V3M4.5 13V14.5M11.5 13V14.5M1.5 4.5H3M1.5 11.5H3M13 4.5H14.5M13 11.5H14.5"/>"#;
    COLOUR_SPACES = "colour-spaces" r#"<circle cx="8" cy="5.8" r="3.3"/><circle cx="5.8" cy="10" r="3.3"/><circle cx="10.2" cy="10" r="3.3"/>"#;
    ANNOTATION_COUNTS = "annotation-counts" r#"<path d="M2.5 3.5H13.5V11H8.5L5.5 13.5V11H2.5V3.5ZM5 6H11M5 8.5H9"/>"#;
    RECOGNISE = "recognise-pages" r#"<path d="M2.5 5V2.5H5M11 2.5H13.5V5M13.5 11V13.5H11M5 13.5H2.5V11M5 5.5H11M5 8H11M5 10.5H9"/>"#;
    PRINT_TABS = "print-all-tabs" r#"<path d="M4.5 7V4.5H11.5V7M6 4.5V2.5H13V5.5M4.5 11.5H2.5V7H13.5V11.5H11.5M4.5 9.5H11.5V13.5H4.5V9.5Z"/>"#;
    SEARCHABLE = "searchable-copy" r#"<path d="M7 13.5H3.5V2.5H12.5V7M5.5 5.5H10.5M5.5 8H7.5"/><circle cx="10.5" cy="10.5" r="2.3"/><path d="M12.2 12.2L14 14"/>"#;
    REPLACE_PAGES = "replace-pages" r#"<path d="M2.5 3H8.5V10.5H2.5V3ZM7.5 5.5H13.5V13H7.5V5.5Z"/><path d="M10.5 2.5L12.5 4L10.5 5.5M5.5 10.5L3.5 12L5.5 13.5"/>"#;
    OVERLAY = "overlay-with" r#"<path d="M2.5 2.5H10.5V10.5H2.5V2.5Z"/><path d="M5.5 5.5H13.5V13.5H5.5V5.5Z" stroke-dasharray="2 1.5"/>"#;
    MARKUPS = "markups" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM2.5 6.5H13.5M2.5 9.5H13.5M5.5 6.5V12.5"/>"#;
    TAKEOFF_CSV = "export-takeoff-csv" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM2.5 6.5H13.5M6.5 6.5V12.5M10 6.5V12.5"/>"#;
    MARKUP_SUMMARY = "export-markup-summary" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM5.5 5.5H10.5M5.5 8H10.5M5.5 10.5H8"/>"#;
}

/// The tools of `g` that can run now.
pub fn runs(s: &App, g: &Group) -> Vec<&'static Command> {
    g.tools.iter().filter_map(|id| commands::by_id(id)).filter(|c| c.is_enabled(s)).collect()
}

/// What a tool is called in the panel and the menu, away from its own menu: "Export as Word", not
/// Export's "Word…".
fn words(c: &Command) -> String {
    if c.sub().is_some() { c.name() } else { c.title().to_string() }
}

/// All tools…: the panel open, or closed again.
pub fn toggle(s: &mut App, _: &mut Tx) {
    s.custom.menu = if s.custom.menu == Some(ID) { None } else { Some(ID) };
}

/// The panel, under ⋯ (or its own button, for a person who put one in the toolbar): four columns
/// side by side, two over two in a narrow window, one in the narrowest, scrolling when the window
/// is too low for it.
pub fn layer(s: &App, k: &Kit, under: &str, layer: &mut Vec<El>) {
    if s.custom.menu != Some(ID) || s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    let groups: Vec<(&Group, Vec<&'static Command>)> = GROUPS.iter().map(|g| (g, runs(s, g))).filter(|(_, tools)| !tools.is_empty()).collect();
    // As wide as the longest name and its keys, within bounds: past them a name is cut.
    let measure = |w: &str| rune::text::measure(w, &[], k.ty.ui, None).0.ceil();
    let need = |c: &Command| {
        let keys = crate::keymap::label(c.id());
        measure(&words(c)) + if keys.is_empty() { 0.0 } else { measure(&keys) + 8.0 } + 16.0 + 16.0 + 8.0 + 2.0
    };
    let longest = groups.iter().flat_map(|(_, tools)| tools).map(|c| need(c)).fold(COL_W[0], f32::max).min(COL_W[1]);
    let room = s.canvas[0] - 2.0 * crate::chrome::INSET - 2.0 * PAD;
    let share = |n: usize| (room - (n - 1) as f32 * COL_GAP) / n as f32;
    let n = [4, 2].into_iter().find(|&n| share(n) >= longest.min(FOUR_W)).unwrap_or(1);
    let w = longest.min(share(n)).floor();
    let columns = (0..n).map(|at| {
        col().w(w).gap(12.0).children(groups.iter().skip(at).step_by(n).map(|(g, tools)| {
            col()
                .key(g.id)
                .role("group")
                .label((g.title)())
                .w_full()
                .child(text((g.title)()).font(k.ty.small_medium).color(k.c.text_faint).px(8.0).pt(4.0).pb(4.0).truncate())
                .children(tools.iter().map(|c| entry(k, c, need(c) > w)))
        }))
    });
    let body = col()
        .key("all-tools-scroll")
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_edge_fade(16.0)
        .child(row().gap(COL_GAP).items_start().directional_focus().children(columns))
        .scroll_bar(k)
        // A press between the tools stays in the panel: the scrim under it would close it.
        .on_press(|_: &mut App| {})
        .role("group");
    Popover::new(ID)
        .label(t::all_tools().trim_end_matches('…').trim_end())
        .anchor_key(under)
        .open(true)
        .placement(Placement::BottomEnd)
        .gutter(crate::own_menu::GUTTER)
        .padding(PAD)
        .width(n as f32 * w + (n - 1) as f32 * COL_GAP + 2.0 * PAD)
        .on_close(|s: &mut App| s.custom.menu = None)
        .child(body)
        .build_overlay(k, layer);
}

/// A tool in the panel: its icon, name and keys, the name in a tooltip too when it's `cut`. A press
/// closes the panel and runs it.
fn entry(k: &Kit, c: &'static Command, cut: bool) -> El {
    let name = words(c);
    let keys = crate::keymap::label(c.id());
    let glyph = match c.tool {
        Some((_, i)) => icon(i, 16.0).color(k.c.icon_base),
        None => el().size(16.0, 16.0),
    };
    let r = row()
        .key(format!("all-tools-{}", c.id()))
        .role("button")
        .label(name.clone())
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.md)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, k.c.border_focus)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            s.custom.menu = None;
            c.run(s, tx);
        })
        .child(glyph)
        .child(text(name.clone()).font(k.ty.ui).color(k.c.text_base).truncate().grow(1.0).shrink().min_w(0.0).a11y_hidden())
        .children((!keys.is_empty()).then(|| text(keys).font(k.ty.small).color(k.c.text_faint).a11y_hidden()));
    k.interactive(if cut { r.help(name) } else { r })
}

/// ≡ ▸ Tools: a submenu for each group with a tool that can run now.
pub fn menu(s: &App, item_of: &dyn Fn(usize, &Command) -> Item) -> Vec<Row> {
    let all = commands::all();
    GROUPS
        .iter()
        .fold(Rows::new(), |rows, g| {
            let tools = runs(s, g).into_iter().fold(Rows::new(), |rows, c| match all.iter().position(|x| std::ptr::eq(x, c)) {
                Some(i) => rows.item(item_of(i, c).titled(words(c))),
                None => rows,
            });
            let tools = tools.done();
            rows.item_if(!tools.is_empty(), Item::new(g.id, (g.title)()).submenu(tools))
        })
        .done()
}

/// macOS's Tools menu: the same groups. A tool that's in another menu too has its keys there, and
/// an id of its own here, so an id still names one item.
pub fn menu_bar(s: Option<&App>) -> Vec<rune::MenuItem<App>> {
    let on = |c: &Command| s.is_none_or(|s| c.is_enabled(s));
    GROUPS
        .iter()
        .map(|g| {
            let tools: Vec<&'static Command> = g.tools.iter().filter_map(|id| commands::by_id(id)).collect();
            let items = tools.iter().map(|&c| {
                let id = if c.menu() == "Tools" { c.id().to_string() } else { format!("tools-{}", c.id()) };
                rune::MenuItem::with_action(words(c), move |s: &mut App, tx: &mut Tx| c.run(s, tx)).id(id).enabled(on(c))
            });
            rune::MenuItem::submenu((g.title)(), items.collect::<Vec<_>>()).id(g.id).menu("Tools").enabled(tools.iter().any(|c| on(c)))
        })
        .collect()
}
