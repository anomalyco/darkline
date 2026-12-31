//! Every PDF tool in one place, sorted by what it's for: the panel under the toolbar's ⋯ (All
//! tools…). Each tool uses the command table for its title, keys and action. The panel omits
//! unavailable tools. Customize toolbar… can add the panel or an individual tool.

use crate::app::App;
use crate::commands::{self, Command};
use reader_i18n::t;
use rune::{El, Icon, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Kit, Placement, Popover, ScrollBar};

/// One heading of the panel, and its tools by command id.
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
        tools: &["create-pdf-from-images", "export-word", "export-excel", "export-markdown", "export-text", "export-images", "export-embedded-images", "export-takeoff-csv", "export-markup-summary", "save-as-pdfa", "convert-to-pdf", "find-form-fields", "recognise-all-pages", "save-searchable-pdf", "print-all-tabs"],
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
    FORM_FIELDS = "find-form-fields" r#"<path d="M2.5 3.5H13.5V7.5H2.5V3.5ZM4.5 5V6M2.5 10.5H5.5V13.5H2.5V10.5ZM8 12H13.5"/>"#;
    RECOGNISE = "recognise-pages" r#"<path d="M2.5 5V2.5H5M11 2.5H13.5V5M13.5 11V13.5H11M5 13.5H2.5V11M5 5.5H11M5 8H11M5 10.5H9"/>"#;
    PRINT_TABS = "print-all-tabs" r#"<path d="M4.5 7V4.5H11.5V7M6 4.5V2.5H13V5.5M4.5 11.5H2.5V7H13.5V11.5H11.5M4.5 9.5H11.5V13.5H4.5V9.5Z"/>"#;
    SEARCHABLE = "searchable-copy" r#"<path d="M7 13.5H3.5V2.5H12.5V7M5.5 5.5H10.5M5.5 8H7.5"/><circle cx="10.5" cy="10.5" r="2.3"/><path d="M12.2 12.2L14 14"/>"#;
    REPLACE_PAGES = "replace-pages" r#"<path d="M2.5 3H8.5V10.5H2.5V3ZM7.5 5.5H13.5V13H7.5V5.5Z"/><path d="M10.5 2.5L12.5 4L10.5 5.5M5.5 10.5L3.5 12L5.5 13.5"/>"#;
    OVERLAY = "overlay-with" r#"<path d="M2.5 2.5H10.5V10.5H2.5V2.5Z"/><path d="M5.5 5.5H13.5V13.5H5.5V5.5Z" stroke-dasharray="2 1.5"/>"#;
    MARKUPS = "markups" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM2.5 6.5H13.5M2.5 9.5H13.5M5.5 6.5V12.5"/>"#;
    TAKEOFF_CSV = "export-takeoff-csv" r#"<path d="M2.5 3.5H13.5V12.5H2.5V3.5ZM2.5 6.5H13.5M6.5 6.5V12.5M10 6.5V12.5"/>"#;
    MARKUP_SUMMARY = "export-markup-summary" r#"<path d="M3.5 2.5H12.5V13.5H3.5V2.5ZM5.5 5.5H10.5M5.5 8H10.5M5.5 10.5H8"/>"#;
}

/// Whether at least one tool in the panel can run now.
pub fn any(s: &App) -> bool {
    GROUPS.iter().any(|g| g.tools.iter().filter_map(|id| commands::by_id(id)).any(|c| c.is_enabled(s)))
}

/// The tools of `g` that can run now.
pub fn runs(s: &App, g: &Group) -> Vec<&'static Command> {
    g.tools.iter().filter_map(|id| commands::by_id(id)).filter(|c| c.is_enabled(s)).collect()
}

/// In the panel, use the full title of commands shortened inside a submenu.
fn words(c: &Command) -> String {
    c.long_title().unwrap_or_else(|| c.title()).to_string()
}

/// All tools…: the panel open, or closed again.
pub fn toggle(s: &mut App, _: &mut Tx) {
    s.custom.menu = if s.custom.menu == Some(ID) || !any(s) { None } else { Some(ID) };
}

/// The panel, under ⋯ (or its own button, for a person who put one in the toolbar): up to one
/// column per shown heading side by side (at most four), collapsing to two in a narrow window and
/// one in the narrowest, scrolling when the window is too low for it.
pub fn layer(s: &App, k: &Kit, under: &str, layer: &mut Vec<El>) {
    if s.custom.menu != Some(ID) || s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    let groups: Vec<(&Group, Vec<&'static Command>)> = GROUPS.iter().map(|g| (g, runs(s, g))).filter(|(_, tools)| !tools.is_empty()).collect();
    if groups.is_empty() {
        return;
    }
    // As wide as the longest name and its keys, within bounds: past them a name is cut.
    let measure = |w: &str| rune::text::measure(w, &[], k.ty.ui, None).0.ceil();
    let need = |c: &Command| {
        let keys = crate::keymap::label(c.id());
        measure(&words(c)) + if keys.is_empty() { 0.0 } else { measure(&keys) + 8.0 } + 16.0 + 16.0 + 8.0 + 2.0
    };
    let longest = groups.iter().flat_map(|(_, tools)| tools).map(|c| need(c)).fold(COL_W[0], f32::max).min(COL_W[1]);
    let room = s.canvas[0] - 2.0 * crate::chrome::INSET - 2.0 * PAD;
    if room < 1.0 {
        return;
    }
    let share = |n: usize| (room - (n - 1) as f32 * COL_GAP) / n as f32;
    let min_col = longest.min(FOUR_W);
    // Never more columns than headings: an EPUB shows two and a read-only PDF three, so reserving
    // four leaves blank columns. Four headings still step straight from 4 to 2 (2+2 over 2+1+1).
    let candidates: &[usize] = match groups.len() {
        1 => &[1],
        2 => &[2, 1],
        3 => &[3, 2, 1],
        _ => &[4, 2, 1],
    };
    let n = candidates.iter().copied().find(|&n| share(n) >= min_col).unwrap_or(1);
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
    let mut r = row()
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
        .children((!keys.is_empty()).then(|| text(keys.clone()).font(k.ty.small).color(k.c.text_faint).dir(rune::Direction::Ltr).a11y_hidden()));
    if !keys.is_empty() {
        r = r.shortcut_hint(keys);
    }
    k.interactive(if cut { r.help(name) } else { r })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf() -> Vec<u8> {
        let objs = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >>\nendobj\n",
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >>\nendobj\n",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for o in objs {
            offsets.push(pdf.len());
            pdf.extend_from_slice(o.as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    fn minimal_epub() -> Vec<u8> {
        let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="pub-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="pub-id">urn:uuid:12251225-1225-4225-8225-122512251225</dc:identifier>
    <dc:title>All Tools Width EPUB</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
        let ch1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter 1</title></head>
<body><h1>Chapter 1</h1><p>Body text.</p></body></html>"#;
        let entries = vec![
            ("mimetype".to_string(), b"application/epub+zip".to_vec()),
            ("META-INF/container.xml".to_string(), container.as_bytes().to_vec()),
            ("OEBPS/content.opf".to_string(), opf.as_bytes().to_vec()),
            ("OEBPS/ch1.xhtml".to_string(), ch1.as_bytes().to_vec()),
        ];
        reader_export::images::bundle_zip(&entries).expect("bundle epub")
    }

    fn doc_app(doc: reader_core::Document, name: &str, canvas: [f32; 2]) -> App {
        let n = doc.page_count().max(1);
        let sizes = std::sync::Arc::new((0..n).map(|p| doc.page_size(p).unwrap_or(reader_core::Size::new(600.0, 800.0))).collect::<Vec<_>>());
        let mut app = crate::app::init();
        app.viewport = [canvas[0], (canvas[1] - 200.0).max(0.0)];
        app.canvas = canvas;
        app.scale = 1.0;
        app.sidebar = false;
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from(name));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        app.custom.menu = Some(ID);
        app
    }

    fn view_base(s: &App, cx: &mut rune::Cx<App>, rtl: bool) -> El {
        let k = crate::chrome::kit(false);
        let mut overlays = Vec::new();
        crate::tools::layers(s, k, &mut overlays);
        let under = match s.own_menu.as_ref().map(|o| o.at.clone()) {
            Some(crate::own_menu::At::Under(key)) => cx.window_layout_with(key.as_str(), |r| r),
            _ => None,
        };
        crate::own_menu::layer(s, k, under, Some(s.canvas[0]), &mut overlays);
        let base = col().w_full().h_full().child(crate::chrome::toolbar(s, k).w(s.canvas[0]));
        let root = rune_kit::root(base, overlays);
        if rtl { root.dir(rune::Direction::Rtl) } else { root }
    }

    fn view_ltr(s: &App, cx: &mut rune::Cx<App>) -> El {
        view_base(s, cx, false)
    }

    fn view_rtl(s: &App, cx: &mut rune::Cx<App>) -> El {
        view_base(s, cx, true)
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(0.35);
        rt.frame(1.0 / 60.0);
    }

    fn distinct_xs(rects: &[[f32; 4]]) -> usize {
        let mut xs: Vec<f32> = Vec::new();
        for r in rects {
            if !xs.iter().any(|x| (*x - r[0]).abs() <= 1.0) {
                xs.push(r[0]);
            }
        }
        xs.len()
    }

    fn union_x(rects: &[[f32; 4]]) -> (f32, f32) {
        let left = rects.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
        let right = rects.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
        (left, right)
    }

    fn assert_panel_fits(rt: &rune::Runtime<App>, w: f32, expected_groups: usize, expected_cols: usize, ctx: &str) -> [f32; 4] {
        let pop = rt.presented("all-tools-content").unwrap_or_else(|| panic!("{ctx}: missing all-tools-content")).0;
        assert!(pop[2] > 0.0, "{ctx}: popover width must be positive: {pop:?}");
        assert!(pop[0] >= -0.5 && pop[0] + pop[2] <= w + 0.5, "{ctx}: popover overflows window {w}: {pop:?}");

        let group_rects: Vec<[f32; 4]> = GROUPS.iter().filter_map(|g| rt.presented(g.id).map(|(r, _)| r)).collect();
        assert_eq!(group_rects.len(), expected_groups, "{ctx}: wrong number of heading groups");
        assert_eq!(distinct_xs(&group_rects), expected_cols, "{ctx}: wrong number of columns (groups={group_rects:?})");

        for (i, a) in group_rects.iter().enumerate() {
            assert!(a[0] >= pop[0] - 0.5 && a[0] + a[2] <= pop[0] + pop[2] + 0.5, "{ctx}: group {i} escapes popover: {a:?} vs {pop:?}");
            for (j, b) in group_rects[..i].iter().enumerate() {
                let overlap_x = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
                let overlap_y = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
                assert!(overlap_x <= 0.5 || overlap_y <= 0.5, "{ctx}: groups {i} and {j} overlap: {a:?} vs {b:?}");
            }
        }

        // Symmetric horizontal tightness: no blank trailing columns in LTR or RTL.
        let (u_left, u_right) = union_x(&group_rects);
        let left_margin = u_left - pop[0];
        let right_margin = (pop[0] + pop[2]) - u_right;
        assert!(
            (-0.5..=PAD + 2.0).contains(&left_margin) && (-0.5..=PAD + 2.0).contains(&right_margin),
            "{ctx}: blank horizontal margin in popover (left={left_margin:.1}, right={right_margin:.1}, pop={pop:?}, groups={group_rects:?})"
        );

        let issues = rt.a11y_audit();
        assert!(issues.is_empty(), "{ctx}: a11y_audit defects: {issues:?}");
        pop
    }

    /// Refs #1225: All tools sizes its columns to the headings shown for the open document so a
    /// read-only EPUB (two headings) renders compactly without empty trailing columns, in LTR and
    /// RTL, across wide and narrow windows, and never emits a negative-width popover.
    #[test]
    fn all_tools_popover_fits_shown_headings_on_epub_and_pdf() {
        crate::config::with_test("", || {
            let pdf_doc = || reader_core::Document::from_bytes(minimal_pdf(), None).expect("open pdf");
            let epub_doc = || reader_core::Document::from_bytes_named(minimal_epub(), Some("book.epub"), None).expect("open epub");

            for rtl in [false, true] {
                let view = if rtl { view_rtl } else { view_ltr };
                let dir = if rtl { "rtl" } else { "ltr" };

                let mut pdf_rt = rune::Runtime::new(doc_app(pdf_doc(), "doc.pdf", [1280.0, 800.0]), view, (1280.0, 800.0), rune::Env::new(false, 1.0));
                settle(&mut pdf_rt);
                let pdf_pop = assert_panel_fits(&pdf_rt, 1280.0, 4, 4, &format!("pdf 1280 {dir}"));

                let mut epub_rt = rune::Runtime::new(doc_app(epub_doc(), "book.epub", [1280.0, 800.0]), view, (1280.0, 800.0), rune::Env::new(false, 1.0));
                settle(&mut epub_rt);
                let epub_pop = assert_panel_fits(&epub_rt, 1280.0, 2, 2, &format!("epub 1280 {dir}"));
                assert!(
                    epub_pop[2] <= 0.65 * pdf_pop[2],
                    "{dir}: EPUB popover ({:.1}) should be substantially narrower than 4-column PDF popover ({:.1})",
                    epub_pop[2],
                    pdf_pop[2]
                );

                // In RTL, Organize is the first heading so it sits to the right of Convert.
                let org = epub_rt.presented("tools-organize").expect("tools-organize").0;
                let conv = epub_rt.presented("tools-convert").expect("tools-convert").0;
                if rtl {
                    assert!(org[0] > conv[0], "rtl: Organize ({org:?}) should sit right of Convert ({conv:?})");
                } else {
                    assert!(org[0] < conv[0], "ltr: Organize ({org:?}) should sit left of Convert ({conv:?})");
                }

                // Clicking inside the old 4-column footprint outside the compact 2-column EPUB
                // popover hits the scrim and closes All tools (no stale invisible hit box).
                let outside_x = if rtl { epub_pop[0] + epub_pop[2] + 80.0 } else { epub_pop[0] - 80.0 };
                let outside_y = epub_pop[1] + epub_pop[3] * 0.5;
                epub_rt.pointer_move(outside_x, outside_y);
                epub_rt.pointer_down(outside_x, outside_y);
                epub_rt.pointer_up(outside_x, outside_y);
                settle(&mut epub_rt);
                assert_eq!(epub_rt.state.custom.menu, None, "{dir}: click outside compact EPUB popover should close All tools");
            }

            // Responsive breakpoints on EPUB: 2 columns at 937/700/500, 1 column at 344.
            for (width, expected_cols) in [(937.0, 2), (700.0, 2), (500.0, 2), (344.0, 1)] {
                let mut rt = rune::Runtime::new(doc_app(epub_doc(), "book.epub", [width, 800.0]), view_ltr, (width, 800.0), rune::Env::new(false, 1.0));
                settle(&mut rt);
                assert_panel_fits(&rt, width, 2, expected_cols, &format!("epub {width}"));
            }

            // Narrow PDF (344 pt) also stays contained with 1 column and clean a11y.
            let mut narrow_pdf = rune::Runtime::new(doc_app(pdf_doc(), "doc.pdf", [344.0, 800.0]), view_ltr, (344.0, 800.0), rune::Env::new(false, 1.0));
            settle(&mut narrow_pdf);
            assert_panel_fits(&narrow_pdf, 344.0, 4, 1, "pdf 344");

            // Degenerate zero / tiny canvas width never panics or emits a negative-width popover.
            for tiny in [0.0_f32, 16.0, 32.0] {
                let mut rt = rune::Runtime::new(doc_app(epub_doc(), "book.epub", [tiny, 800.0]), view_ltr, (tiny.max(1.0), 800.0), rune::Env::new(false, 1.0));
                settle(&mut rt);
                assert!(rt.presented("all-tools-content").is_none(), "tiny canvas {tiny} should skip popover cleanly");
            }
        });
    }
}
