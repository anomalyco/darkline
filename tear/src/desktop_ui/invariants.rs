//! Hardened UI invariant probes for `desktop-ui`:
//! - `PropertiesProbe`: Properties dialog across all tabs (plus `props-hidden` scroll-into-view),
//!   narrow `580x480`, `1.5x` text scale, and hostile strings (80+ char URL, 40-range page list,
//!   RTL Arabic, CJK) (#822, #870).
//! - `NotePopoverProbe`: sticky-note popover + selection rects + Notes sidebar with hostile
//!   strings and tall multiline content, across normal/narrow/`1.5x` scale (#912).
//! - `SidebarGapProbe`: thumbnail sidebar hover `+` insert-page button (`gap-plus`) and hover
//!   strips vs scroll bar track, thumb, and resize grip (#818).
//! - `EmptyTabPointer`: hover, drag, and right-click on Start, loading, and error tabs (#813).
//! - `FitPageStep`: repeated real `Space` / `Shift+Space` in `Fit::Page` (Single Page and TwoUp,
//!   with/without cover, uniform and mixed-height/thin rows, fractional scale) verifying zero
//!   cumulative drift and no reverse/stall (#914).
//! - Real Rune view wrappers for non-tautological `--bug-name` fault injection.

use super::{FRAME, Pdf, Rt, WINDOW, settle, stream};
use crate::ui_geometry::{self, HOSTILE_CJK, HOSTILE_RANGES, HOSTILE_RTL, HOSTILE_STRINGS, HOSTILE_URL};
use reader_core::Document;
use reader_desktop::app::App;
use reader_desktop::edit::document::{self, PropsSection, PropsTab};
use reader_desktop::edit::markup::{self, Tool};
use reader_desktop::edit::Panel;
use reader_desktop::layout::{Arrange, GAP, Layout};
use reader_desktop::rune::{AppSpec, Cx, El, Key, KeyEvent, Mods, PointerButton, PopupMenuRequest, ScrollBars, TextEdit, Tx, col, el, text};
use reader_desktop::tab::{Fit, Tab, fit_zoom_of};
use std::path::Path;
use std::sync::Arc;

pub const BUG_GEOM_OVERFLOW: &str = "desktop-ui-geometry-overflow";
pub const BUG_GEOM_OVERLAP: &str = "desktop-ui-geometry-overlap";
pub const BUG_SIDEBAR_PLUS_OVERLAP: &str = "desktop-ui-sidebar-plus-overlap";
pub const BUG_TOP_EDGE_TAB_MISS: &str = "desktop-ui-top-edge-tab-miss";
pub const BUG_FIT_PAGE_DRIFT: &str = "desktop-ui-fit-page-drift";
pub const BUG_EMPTY_TAB_MENU: &str = "desktop-ui-empty-tab-menu";
pub const BUG_PILL_CORNERS: &str = "annotation-pill-square-corners";
pub const BUG_ALL_TOOLS_EMPTY_COLUMNS: &str = "all-tools-empty-columns";
pub const BUG_EPUB_NOTE_CLIPS_CJK: &str = "epub-note-preview-clips-cjk";

pub const NARROW: (f32, f32) = (580.0, 480.0);
const SCRATCH_ID: u64 = u64::MAX - 100;

/// Build the headless `rune::App` with a real view-level fault wrapper when `bug` names one of
/// the layout or hit-test planted regressions; otherwise returns `build_headless_app(WINDOW)`.
pub fn build_app(bug: Option<&str>) -> reader_desktop::rune::App<App> {
    let view_fn: fn(&App, &mut Cx<App>) -> El = match bug {
        Some(BUG_GEOM_OVERFLOW) => view_geom_overflow,
        Some(BUG_GEOM_OVERLAP) => view_geom_overlap,
        Some(BUG_SIDEBAR_PLUS_OVERLAP) => view_sidebar_plus_overlap,
        Some(BUG_TOP_EDGE_TAB_MISS) => view_top_edge_miss,
        Some(BUG_PILL_CORNERS) => view_pill_square_corners,
        Some(BUG_ALL_TOOLS_EMPTY_COLUMNS) => view_all_tools_empty_columns,
        Some(BUG_EPUB_NOTE_CLIPS_CJK) => view_epub_note_preview_clips_cjk,
        _ => return reader_desktop::build_headless_app(WINDOW),
    };
    let spec = AppSpec {
        setup: Some(reader_desktop::app::setup),
        poll: Some(reader_desktop::app::poll),
        on_key: Some(reader_desktop::keymap::after),
        min_size: Some((480.0, 360.0)),
        ..AppSpec::new(reader_desktop::brand::NAME, WINDOW, reader_desktop::app::init_headless, view_fn)
    };
    reader_desktop::rune::App::new(spec)
        .tab_visits_controls(true)
        .wheel_glide(reader_desktop::app::smooth_scroll())
        .modifier_keys()
        .on_key_capture(reader_desktop::keymap::dispatch)
        .on_key_up_capture(reader_desktop::keymap::key_up_capture)
        .on_modifiers(|s: &mut App, m: Mods, tx: &mut Tx| {
            reader_desktop::keymap::alt_mods(s, m, tx);
            if !reader_desktop::split::alt(s, m.alt) {
                tx.live_only();
            }
        })
        .on_focus(|s: &mut App, focused: bool, _tx: &mut Tx| {
            if !focused {
                s.stop_key_scroll();
                s.held = None;
                s.space = None;
            }
        })
        .on_visibility(|s: &mut App, visible: bool, _tx: &mut Tx| {
            if !visible {
                s.stop_key_scroll();
                s.held = None;
                s.space = None;
            }
        })
        .on_popup_menu(|s: &mut App, req: PopupMenuRequest, _tx: &mut Tx| {
            s.stop_key_scroll();
            s.popup = Some(req);
        })
        .on_rest(reader_desktop::rest::on_rest)
        .on_close_request(reader_desktop::edit::on_close_request)
        .on_quit_request(reader_desktop::edit::on_quit_request)
}

fn view_all_tools_empty_columns(s: &App, cx: &mut Cx<App>) -> El {
    // Pre-#1225: All tools always reserved four columns on wide windows even when a read-only
    // EPUB only showed two headings, leaving the right half of the popover blank.
    fn widen_popover(e: &mut El, target_w: f32) {
        if e.key_ref() == Some("all-tools-content") {
            let owned = std::mem::replace(e, el());
            *e = owned.w(target_w);
            return;
        }
        for c in &mut e.children {
            widen_popover(c, target_w);
        }
    }
    let mut root = reader_desktop::view(s, cx);
    if s.custom.menu == Some(reader_desktop::toolbox::ID)
        && s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| !d.is_editable())
        && s.canvas[0] >= 900.0
    {
        let four_col_w = (s.canvas[0] - 16.0).min(856.0);
        widen_popover(&mut root, four_col_w);
    }
    root
}

fn view_epub_note_preview_clips_cjk(s: &App, cx: &mut Cx<App>) -> El {
    // Pre-#1263: whitespace-splitting counted CJK and unspaced URLs as one line, clamping the
    // note preview scroll viewport to 80 pt and clipping the remaining wrapped lines.
    fn clamp_note_scroll(e: &mut El) {
        if e.key_ref() == Some("link-preview-note-scroll-scroll-area") {
            let owned = std::mem::replace(e, el());
            *e = owned.h(80.0);
            return;
        }
        for c in &mut e.children {
            clamp_note_scroll(c);
        }
    }
    let mut root = reader_desktop::view(s, cx);
    clamp_note_scroll(&mut root);
    root
}

fn view_pill_square_corners(s: &App, cx: &mut Cx<App>) -> El {
    fn square_pill_buttons(e: &mut El) {
        if matches!(e.key_ref(), Some("pill-done" | "pill-Pen")) {
            e.vis.radius = 8.0;
        }
        for c in &mut e.children {
            square_pill_buttons(c);
        }
    }
    let mut root = reader_desktop::view(s, cx);
    square_pill_buttons(&mut root);
    root
}

fn view_geom_overflow(s: &App, cx: &mut Cx<App>) -> El {
    let root = reader_desktop::view(s, cx);
    if s.edit.dc.open.is_some() {
        root.child(
            col()
                .key("planted-dialog")
                .role("dialog")
                .absolute(40.0, 40.0)
                .size(180.0, 80.0)
                .child(text(HOSTILE_URL)),
        )
    } else {
        root
    }
}

fn view_geom_overlap(s: &App, cx: &mut Cx<App>) -> El {
    let root = reader_desktop::view(s, cx);
    if s.edit.dc.open.is_some() {
        root.child(
            el()
                .key("planted-dialog")
                .role("dialog")
                .absolute(40.0, 40.0)
                .size(240.0, 80.0)
                .child(text("Property Label").absolute(8.0, 8.0))
                .child(text("Overlapping Value").absolute(14.0, 8.0)),
        )
    } else {
        root
    }
}

fn view_sidebar_plus_overlap(s: &App, cx: &mut Cx<App>) -> El {
    let root = reader_desktop::view(s, cx);
    // Pre-#818: the 20 pt `+` button sat 4 pt from the sidebar's right edge, overlapping the 14 pt
    // scroll bar track by 10 pt.
    if s.sidebar && s.edit.gap.is_some() {
        root.child(el().key("gap-plus").absolute(s.sidebar_w - 24.0, 140.0).size(20.0, 20.0))
    } else {
        root
    }
}

fn view_top_edge_miss(s: &App, cx: &mut Cx<App>) -> El {
    // Pre-#894: a 4 pt dead strip above the horizontal tab bar prevents y = 0.5 clicks from
    // hitting tabs or `+`.
    let inner = reader_desktop::view(s, cx);
    col().w_full().h_full().pt(4.0).child(inner)
}

fn utf16be_hex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 4 + 6);
    out.push_str("<FEFF");
    for u in s.encode_utf16() {
        use std::fmt::Write;
        let _ = write!(out, "{u:04X}");
    }
    out.push('>');
    out
}

fn sizes_pdf(sizes: &[(f64, f64)]) -> Vec<u8> {
    let mut p = Pdf::new();
    let n = sizes.len();
    let font_id = 3 + n;
    let content_id = font_id + 1;
    let kids: String = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ");
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"));
    for (i, &(w, h)) in sizes.iter().enumerate() {
        p.str(
            3 + i,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"),
        );
    }
    p.str(font_id, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(content_id, stream("BT /F1 12 Tf 40 40 Td (Sample page text) Tj ET", ""));
    p.finish()
}

/// A real PDF carrying hostile metadata (80+ char URL, 40-range list, RTL Arabic, CJK), a long
/// unbroken font name, a long unbroken embedded attachment filename, and 80 alternating-size
/// pages (producing a 40-range page list in Properties -> Pages).
pub fn hostile_pdf() -> Vec<u8> {
    let n = 80usize;
    let mut p = Pdf::new();
    let font_even = 3 + n;
    let font_odd = font_even + 1;
    let content_even = font_odd + 1;
    let content_odd = content_even + 1;
    let cs_even = content_odd + 1;
    let annot_even = cs_even + 1;
    let annot_odd = annot_even + 1;
    let ef_stream_id = annot_odd + 1;
    let filespec_id = ef_stream_id + 1;
    let names_id = filespec_id + 1;
    let info_id = names_id + 1;
    let kids: String = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ");
    p.str(1, format!("<< /Type /Catalog /Pages 2 0 R /Names << /EmbeddedFiles {names_id} 0 R >> >>"));
    p.str(2, format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"));
    // Alternate page sizes, fonts, colour spaces, and annotation subtypes on even/odd pages so
    // Page Sizes, Fonts, Colour, and Annotations tables all render 40-range page lists (#822).
    for i in 0..n {
        if i % 2 == 0 {
            p.str(
                3 + i,
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_even} 0 R >> /ColorSpace << /CS1 {cs_even} 0 R >> >> /Contents {content_even} 0 R /Annots [{annot_even} 0 R] >>"),
            );
        } else {
            p.str(
                3 + i,
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 700] /Resources << /Font << /F2 {font_odd} 0 R >> >> /Contents {content_odd} 0 R /Annots [{annot_odd} 0 R] >>"),
            );
        }
    }
    p.str(
        font_even,
        "<< /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+VeryLongUnbrokenFontFamilyNameForLayoutOverflowVerification0123456789 /Encoding /WinAnsiEncoding >>",
    );
    p.str(
        font_odd,
        "<< /Type /Font /Subtype /Type1 /BaseFont /GHIJKL+SecondVeryLongUnbrokenFontFamilyNameForLayoutOverflowCheck0123456789 /Encoding /WinAnsiEncoding >>",
    );
    p.str(content_even, stream("1 0 0 rg BT /F1 12 Tf 40 700 Td (Hostile even) Tj ET", ""));
    p.str(content_odd, stream("0 1 0 0 k BT /F2 12 Tf 40 600 Td (Hostile odd) Tj ET", ""));
    p.str(
        cs_even,
        "[/Separation /VeryLongUnbrokenSpotColorNameForLayoutOverflowVerification0123456789 /DeviceCMYK << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 0 0 0] /N 1 >>]",
    );
    p.str(
        annot_even,
        "<< /Type /Annot /Subtype /Highlight /Rect [40 690 160 710] /QuadPoints [40 710 160 710 40 690 160 690] /C [1 0.85 0.2] >>",
    );
    p.str(
        annot_odd,
        "<< /Type /Annot /Subtype /Text /Rect [40 580 60 600] /Contents (Note) /C [1 0.85 0.2] >>",
    );
    p.str(ef_stream_id, stream("hello", " /Type /EmbeddedFile"));
    let att_name = "very_long_unbroken_attachment_filename_for_layout_overflow_verification_0123456789abcdef.txt";
    p.str(
        filespec_id,
        format!("<< /Type /Filespec /F ({att_name}) /UF {} /EF << /F {ef_stream_id} 0 R >> >>", utf16be_hex(att_name)),
    );
    p.str(names_id, format!("<< /Names [({att_name}) {filespec_id} 0 R] >>"));
    p.str(
        info_id,
        format!(
            "<< /Title {} /Author {} /Subject {} /Keywords {} /Creator {} /Producer {} >>",
            utf16be_hex(HOSTILE_URL),
            utf16be_hex(HOSTILE_RTL),
            utf16be_hex(HOSTILE_CJK),
            utf16be_hex(HOSTILE_RANGES),
            utf16be_hex(HOSTILE_URL),
            utf16be_hex(HOSTILE_URL),
        ),
    );
    // Append `/Info` in the trailer by patching the single-line trailer from `Pdf::finish`.
    let raw = String::from_utf8(p.finish()).expect("ascii pdf");
    raw.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /Info {info_id} 0 R >>")).into_bytes()
}

pub(super) fn settle_hard(rt: &mut Rt) {
    rt.invalidate();
    for _ in 0..4 {
        rt.frame(FRAME);
        rt.settle_all();
    }
}

pub(super) fn make_scratch_tab(path: &Path, bytes: Vec<u8>, viewport: [f32; 2], scale: f32) -> Result<Tab, String> {
    let doc = Document::from_bytes(bytes, None).map_err(|e| format!("open scratch pdf: {e}"))?;
    let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
    let mut tab = Tab::new(SCRATCH_ID, path.to_path_buf());
    tab.doc = Some(doc);
    tab.outline_loaded = true;
    tab.hints = Some((false, false));
    tab.view.layout = Layout::new(sizes, 1.0, viewport, scale);
    tab.view.placed = true;
    tab.view.viewport = viewport;
    tab.view.vis = reader_desktop::tiles::vis_key(&tab.view, viewport, scale);
    Ok(tab)
}

pub(super) struct ScratchGuard {
    active: usize,
    sidebar: bool,
    notes: bool,
    panel: Panel,
    preferred_panel: Panel,
}

pub(super) fn push_scratch(rt: &mut Rt, tab: Tab) -> ScratchGuard {
    let g = ScratchGuard {
        active: rt.state.active,
        sidebar: rt.state.sidebar,
        notes: rt.state.edit.nt.open,
        panel: rt.state.edit.panel,
        preferred_panel: rt.state.edit.preferred_panel,
    };
    rt.state.tabs.push(tab);
    rt.state.active = rt.state.tabs.len() - 1;
    g
}

pub(super) fn pop_scratch(rt: &mut Rt, g: ScratchGuard) {
    rt.state.tabs.retain(|t| t.id != SCRATCH_ID);
    rt.state.active = g.active.min(rt.state.tabs.len().saturating_sub(1));
    // Re-establish `panel_override_tab` when the prior tab had Outline pinned without an outline.
    if g.panel == Panel::Outline && rt.state.tab().is_some_and(|t| !t.start && t.doc.is_some() && t.outline_loaded && t.outline.is_empty()) {
        reader_desktop::edit::show_panel(&mut rt.state, Panel::Outline);
    }
    rt.state.edit.preferred_panel = g.preferred_panel;
    rt.state.edit.panel = g.panel;
    rt.state.sidebar = g.sidebar;
    rt.state.edit.nt.open = g.notes;
}

pub fn properties_probe(rt: &mut Rt, dir: &Path, tab_idx: u8, narrow: bool, scaled: bool, hostile: u8) -> Result<(), String> {
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;

    let use_hostile_doc = hostile > 0;
    let prev_active = if use_hostile_doc {
        let path = dir.join("hostile_very_long_unbroken_filename_for_properties_dialog_overflow_check_0123456789.pdf");
        if !path.exists() {
            std::fs::write(&path, hostile_pdf()).map_err(|e| e.to_string())?;
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let t = make_scratch_tab(&path, bytes, rt.state.viewport, rt.state.scale)?;
        Some(push_scratch(rt, t))
    } else {
        None
    };

    if narrow {
        rt.set_viewport(NARROW, 1.0);
    }
    if scaled {
        rt.set_system_text_scale(1.5);
    }
    settle_hard(rt);

    let res = (|| -> Result<(), String> {
        let (ptab, hidden_section) = match tab_idx % 6 {
            0 => (PropsTab::Info, false),
            1 => (PropsTab::Security, false),
            2 => (PropsTab::Fonts, false),
            3 => (PropsTab::Attachments, false),
            4 => (PropsTab::Pages, false),
            _ => (PropsTab::Pages, true),
        };
        rt.update(|s, tx| {
            if hidden_section {
                document::open_properties_section(s, PropsTab::Pages, PropsSection::HiddenText, tx);
            } else {
                document::open_properties_tab(s, ptab, false, tx);
            }
            if ptab == PropsTab::Info && hostile > 0 {
                let h = HOSTILE_STRINGS[(hostile as usize - 1) % HOSTILE_STRINGS.len()];
                s.edit.dc.fields = [
                    TextEdit::new(h),
                    TextEdit::new(HOSTILE_RTL),
                    TextEdit::new(HOSTILE_CJK),
                    TextEdit::new(HOSTILE_RANGES),
                ];
            }
        });
        settle_hard(rt);

        let label = format!("props/tab={tab_idx}/narrow={narrow}/scaled={scaled}/hostile={hostile}");
        if hidden_section {
            // Wait for the hidden-text worker and deferred scroll_key_to to settle (#870).
            let mut finished = false;
            for _ in 0..600 {
                let done = rt.elements().iter().any(|e| {
                    !e.exiting
                        && matches!(
                            e.key.as_deref(),
                            Some("props-hidden-empty" | "props-hidden-table" | "props-hidden-failed")
                        )
                });
                rt.frame(FRAME);
                rt.settle_all();
                if done {
                    finished = true;
                    break;
                }
                std::thread::yield_now();
            }
            if !finished {
                return Err(format!("{label}: timed out waiting for props-hidden worker result"));
            }
            settle_hard(rt);
            // Require every expected element so a renamed key or dropped result fails loudly.
            let els = rt.elements();
            let find = |k: &str| els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(k));
            let body = find("props-body-4").ok_or_else(|| format!("{label}: missing props-body-4"))?;
            let hidden = find("props-hidden").ok_or_else(|| format!("{label}: missing props-hidden"))?;
            let close_btn = find("properties-close").ok_or_else(|| format!("{label}: missing properties-close"))?;
            if hidden.visible[2] <= 0.5 || hidden.visible[3] <= 0.5 {
                return Err(format!(
                    "{label}: props-hidden not visible after open: hidden={:?} visible={:?} body={:?}",
                    hidden.rect, hidden.visible, body.rect
                ));
            }
            if !narrow && !scaled && hidden.rect[3] <= body.rect[3] {
                let body_bottom = body.rect[1] + body.rect[3];
                if hidden.rect[1] < body.rect[1] - 0.5 || hidden.rect[1] + hidden.rect[3] > body_bottom + 0.5 {
                    return Err(format!(
                        "{label}: props-hidden clipped (#870): hidden={:?} visible={:?} body={:?}",
                        hidden.rect, hidden.visible, body.rect
                    ));
                }
                let result_el = find("props-hidden-empty")
                    .or_else(|| find("props-hidden-table"))
                    .or_else(|| find("props-hidden-failed"))
                    .ok_or_else(|| format!("{label}: missing props-hidden result element"))?;
                if (result_el.visible[3] - result_el.rect[3]).abs() > 0.5
                    || result_el.rect[1] + result_el.rect[3] > close_btn.rect[1] + 0.5
                {
                    return Err(format!(
                        "{label}: props-hidden result clipped or overlaps Close: result={:?} visible={:?} close={:?}",
                        result_el.rect, result_el.visible, close_btn.rect
                    ));
                }
            }
        }

        ui_geometry::require_clean(rt, &label)?;

        // On the Pages tab of the hostile fixture, wait for the async colour/annotations worker
        // and scroll to each section so off-screen 40-range tables are actually visible and checked
        // for overflow and sibling overlap (#822).
        if ptab == PropsTab::Pages && !hidden_section && use_hostile_doc {
            let mut ready = false;
            for _ in 0..600 {
                let els = rt.elements();
                let has = |k: &str| els.iter().any(|e| !e.exiting && e.key.as_deref() == Some(k));
                if has("props-colour-table") && has("props-annots-table") {
                    ready = true;
                    break;
                }
                rt.frame(FRAME);
                rt.settle_all();
                std::thread::yield_now();
            }
            if !ready {
                return Err(format!("{label}: timed out waiting for props-colour-table and props-annots-table"));
            }
            for (section, required) in [
                ("props-colour", "props-colour-table"),
                ("props-annots", "props-annots-table"),
                ("props-hidden", "props-hidden"),
            ] {
                rt.update(|_, tx| tx.scroll_key_to(section, 8.0));
                settle_hard(rt);
                let el = rt
                    .elements()
                    .into_iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some(required))
                    .ok_or_else(|| format!("{label}/{section}: missing {required} after scroll"))?;
                if el.visible[2] <= 0.5 || el.visible[3] <= 0.5 {
                    return Err(format!(
                        "{label}/{section}: {required} not visible after scroll: rect={:?} visible={:?}",
                        el.rect, el.visible
                    ));
                }
                ui_geometry::require_clean(rt, &format!("{label}/{section}"))?;
            }
        }
        Ok(())
    })();

    rt.state.edit.dc.open = None;
    rt.state.edit.dc.error = None;
    if scaled {
        rt.set_system_text_scale(1.0);
    }
    if narrow {
        rt.set_viewport(WINDOW, 1.0);
    }
    if let Some(prev) = prev_active {
        pop_scratch(rt, prev);
    }
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    settle_hard(rt);
    res
}

pub fn note_popover_probe(rt: &mut Rt, dir: &Path, hostile: u8, narrow: bool, scaled: bool) -> Result<(), String> {
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_tool = rt.state.edit.mk.tool;
    let prev_picked = rt.state.edit.mk.picked;
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);

    let path = dir.join("scratch_note.pdf");
    let bytes = sizes_pdf(&[(600.0, 800.0)]);
    let tab = make_scratch_tab(&path, bytes, rt.state.viewport, rt.state.scale)?;
    let prev_active = push_scratch(rt, tab);
    rt.state.sidebar = false;
    rt.state.edit.nt.open = false;
    if narrow {
        rt.set_viewport(NARROW, 1.0);
    }
    if scaled {
        rt.set_system_text_scale(1.5);
    }
    settle_hard(rt);

    let res = (|| -> Result<(), String> {
        let (vp, _) = rt.presented("viewport").ok_or("no viewport for note probe")?;
        let (cx, cy) = (vp[0] + vp[2] * 0.4, vp[1] + vp[3] * 0.4);
        markup::set_tool(&mut rt.state, Tool::Note);
        settle(rt);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(FRAME);
        rt.pointer_up(cx, cy);
        settle_hard(rt);

        if rt.find("note-bubble").is_none() || rt.find("note-text").is_none() {
            return Err("placing a sticky note did not open note-bubble / note-text".into());
        }

        let base = HOSTILE_STRINGS[(hostile as usize) % HOSTILE_STRINGS.len()];
        let body = if hostile >= 4 {
            // Tall 18-line note to exercise vertical bounding and clipping.
            (0..18).map(|i| format!("line {i:02} {base}")).collect::<Vec<_>>().join("\n")
        } else {
            format!("Note:\n{base}\n{}", "asdf".repeat(20))
        };
        let sel_end = body.len();
        rt.update(move |s, tx| {
            s.edit.mk.note = TextEdit::new(body);
            s.edit.mk.note.set_selection(0, sel_end);
            tx.focus("note-text", false);
        });
        settle_hard(rt);
        let label = format!("note-popover/hostile={hostile}/narrow={narrow}/scaled={scaled}");
        if rt.core().paint.selection_rect_indices.is_empty() {
            return Err(format!("{label}: expected painted selection rects for selected note text"));
        }
        ui_geometry::require_clean(rt, &label)?;

        // Commit the note via Done, then verify both the Notes sidebar card and its inline
        // `note-row-text` editor (with full selection) (#912).
        rt.try_click("note-done").map_err(|e| format!("{label}: note-done click: {e}"))?;
        settle_hard(rt);
        let side_body = if hostile >= 4 {
            (0..18).map(|i| format!("line {i:02} {base}")).collect::<Vec<_>>().join("\n")
        } else {
            format!("Note:\n{base}\n{}", "asdf".repeat(20))
        };
        let side_len = side_body.len();
        rt.state.edit.nt.open = true;
        settle_hard(rt);
        let side_label = format!("notes-sidebar/hostile={hostile}/narrow={narrow}/scaled={scaled}");
        ui_geometry::require_clean(rt, &side_label)?;

        let first = reader_desktop::edit::notes::all(&rt.state)
            .first()
            .map(|n| (n.page, n.annot.index))
            .ok_or_else(|| format!("{side_label}: expected committed note in Notes sidebar"))?;
        rt.update(move |s, tx| {
            s.edit.nt.editing = Some(first);
            s.edit.nt.text = TextEdit::new(side_body);
            s.edit.nt.text.set_selection(0, side_len);
            tx.focus_when_shown("note-row-text", false);
        });
        settle_hard(rt);
        if rt.find("note-row-text").is_none() {
            return Err(format!("{side_label}: note-row-text editor did not mount"));
        }
        if rt.core().paint.selection_rect_indices.is_empty() {
            return Err(format!("{side_label}: expected painted selection rects for note-row-text"));
        }
        ui_geometry::require_clean(rt, &format!("{side_label}/editing"))?;
        Ok(())
    })();

    // Close any open note popover / sidebar editor cleanly and restore state.
    rt.state.edit.nt.editing = None;
    rt.state.edit.nt.text = TextEdit::default();
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    if scaled {
        rt.set_system_text_scale(1.0);
    }
    if narrow {
        rt.set_viewport(WINDOW, 1.0);
    }
    pop_scratch(rt, prev_active);
    rt.state.edit.mk.picked = prev_picked;
    markup::set_tool(&mut rt.state, prev_tool);
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.state.edit.error = None;
    settle_hard(rt);
    res
}

pub fn sidebar_gap_probe(rt: &mut Rt, dir: &Path, narrow_sidebar: bool, always_bar: bool) -> Result<(), String> {
    let prev_sidebar = rt.state.sidebar;
    let prev_sidebar_w = rt.state.sidebar_w;
    let prev_panel = rt.state.edit.panel;
    let prev_notes = rt.state.edit.nt.open;
    let prev_gap = rt.state.edit.gap;
    let prev_gap_menu = rt.state.edit.gap_menu;
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);

    let path = dir.join("scratch_12.pdf");
    let bytes = sizes_pdf(&[(612.0, 792.0); 12]);
    let tab = make_scratch_tab(&path, bytes, rt.state.viewport, rt.state.scale)?;
    let prev_active = push_scratch(rt, tab);

    rt.set_system_scroll_bars(if always_bar { ScrollBars::Always } else { ScrollBars::WhenScrolling });
    rt.state.sidebar = true;
    rt.state.edit.preferred_panel = Panel::Pages;
    rt.state.edit.panel = Panel::Pages;
    rt.state.edit.nt.open = false;
    rt.state.sidebar_w = if narrow_sidebar { reader_desktop::chrome::SIDEBAR_MIN_W } else { reader_desktop::chrome::SIDEBAR_W };
    rt.state.edit.gap = None;
    rt.state.edit.gap_menu = None;
    rt.pointer_move(WINDOW.0 - 40.0, WINDOW.1 * 0.5);
    settle_hard(rt);

    let res = (|| -> Result<(), String> {
        let (thumbs, _) = rt.presented("thumbs").ok_or("missing thumbs viewport")?;
        let has_bar = rt.elements().iter().any(|e| {
            !e.exiting
                && e.key.as_deref() == Some("scroll-bar")
                && e.rect[2] > 0.0
                && e.rect[3] > 0.0
                && e.rect[0] >= thumbs[0] - 1.0
                && e.rect[0] + e.rect[2] <= thumbs[0] + thumbs[2] + 1.0
        });
        if !has_bar {
            return Err("expected active thumbs scroll-bar on 12-page document".into());
        }
        for strip_key in ["p0/gap-before", "p0/gap-after"] {
            let (strip, _) = rt.presented(strip_key).ok_or_else(|| format!("missing {strip_key}"))?;
            rt.pointer_move(strip[0] + strip[2] * 0.5, strip[1] + strip[3] * 0.5);
            rt.frame(FRAME);
            rt.frame(0.25);
            if rt.presented("gap-plus").is_none() {
                return Err(format!("hovering {strip_key} did not reveal gap-plus"));
            }
            ui_geometry::require_clean(rt, &format!("sidebar-gap/{strip_key}/narrow={narrow_sidebar}/always={always_bar}"))?;
        }
        Ok(())
    })();

    rt.pointer_move(WINDOW.0 - 40.0, WINDOW.1 * 0.5);
    rt.set_system_scroll_bars(ScrollBars::WhenScrolling);
    pop_scratch(rt, prev_active);
    rt.state.sidebar = prev_sidebar;
    rt.state.sidebar_w = prev_sidebar_w;
    rt.state.edit.panel = prev_panel;
    rt.state.edit.nt.open = prev_notes;
    rt.state.edit.gap = prev_gap;
    rt.state.edit.gap_menu = prev_gap_menu;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    settle_hard(rt);
    res
}

/// Exercise hover, drag, and right-click on Start (0), loading (1), error without doc (2), and
/// error still holding a loaded document and layout (3) (#813 / #819).
pub fn empty_tab_pointer(rt: &mut Rt, dir: &Path, kind: u8, plant_menu: bool) -> Result<(), String> {
    let tab = match kind % 4 {
        0 => {
            let mut t = Tab::new(SCRATCH_ID, dir.join("pending.pdf"));
            t.start = true;
            t.path.clear();
            t.title = "Start".into();
            t
        }
        1 => Tab::new(SCRATCH_ID, dir.join("pending.pdf")),
        2 => {
            let mut t = Tab::new(SCRATCH_ID, dir.join("pending.pdf"));
            t.error = Some("Could not read PDF: invalid header".into());
            t
        }
        _ => {
            let mut t = make_scratch_tab(&dir.join("errored.pdf"), sizes_pdf(&[(612.0, 792.0)]), rt.state.viewport, rt.state.scale)?;
            t.error = Some("Could not reload PDF: invalid header".into());
            t
        }
    };
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_active = push_scratch(rt, tab);
    settle_hard(rt);

    let res = (|| -> Result<(), String> {
        let (r, _) = rt.presented("viewport").ok_or("no viewport on empty tab")?;
        // Stay in the empty margin so a Start screen's recent card is not right-clicked.
        let (x, y) = (r[0] + 12.0, r[1] + 12.0);
        // Hover
        rt.pointer_move(x, y);
        rt.frame(FRAME);
        rt.pointer_move(x + 24.0, y + 18.0);
        rt.frame(FRAME);
        // Drag
        rt.pointer_down(x, y);
        rt.frame(FRAME);
        rt.pointer_move(x + 40.0, y + 30.0);
        rt.frame(FRAME);
        rt.pointer_up(x + 40.0, y + 30.0);
        settle(rt);
        // Right-click
        rt.button_down(x, y, PointerButton::Secondary);
        rt.frame(FRAME);
        rt.button_up(x, y, PointerButton::Secondary);
        settle(rt);
        if plant_menu {
            reader_desktop::own_menu::open(
                &mut rt.state,
                "Page",
                vec![reader_desktop::own_menu::Row::Item(reader_desktop::own_menu::Item::new("empty-tab-menu", "test"))],
                reader_desktop::own_menu::At::Point(x, y),
                |_, _, _| {},
            );
            settle(rt);
        }
        let s = &rt.state;
        if s.popup.is_some() || s.own_menu.is_some() || s.custom.menu.is_some() {
            return Err(format!("empty tab kind={kind} opened a context menu on right-click"));
        }
        ui_geometry::require_clean(rt, &format!("empty-tab/kind={kind}"))?;
        Ok(())
    })();

    rt.state.popup = None;
    rt.state.own_menu = None;
    rt.state.custom.menu = None;
    pop_scratch(rt, prev_active);
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    settle_hard(rt);
    res
}

fn press_space(rt: &mut Rt, down: bool, plant_drift: bool) -> Result<(), String> {
    if plant_drift {
        // Pre-#914: fixed 40 pt overlap step accumulates drift in Fit::Page.
        let h = (rt.state.viewport[1] - 40.0).max(0.0);
        rt.state.scroll_by(0.0, if down { h } else { -h });
        rt.frame(FRAME);
        return Ok(());
    }
    let mods = if down { Mods::default() } else { Mods { shift: true, ..Mods::default() } };
    let ev = KeyEvent { key: Key::Text(" ".into()), mods };
    rt.key(ev.clone());
    rt.frame(FRAME);
    rt.key_up(ev);
    rt.frame(FRAME);
    for _ in 0..30 {
        if !rt.state.tab().is_some_and(|t| t.view.key_scrolling()) {
            return Ok(());
        }
        rt.frame(FRAME);
    }
    if rt.state.tab().is_some_and(|t| t.view.key_scrolling()) {
        return Err(if down {
            "Space keyboard scroll did not settle within 30 frames".to_string()
        } else {
            "Shift+Space keyboard scroll did not settle within 30 frames".to_string()
        });
    }
    Ok(())
}

/// Repeated `Space` / `Shift+Space` in `Fit::Page` (Single Page and TwoUp, uniform and
/// mixed-height/thin rows) must keep row tops aligned with zero cumulative drift and never
/// reverse or stall (#914).
pub fn fit_page_step(rt: &mut Rt, dir: &Path, two_up: bool, cover: bool, mixed: bool, scale_frac: bool, plant_drift: bool) -> Result<(), String> {
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_scale = rt.state.scale;

    let sizes: Vec<(f64, f64)> = if mixed {
        vec![
            (612.0, 792.0),
            (612.0, 120.0),
            (612.0, 792.0),
            (6120.0, 80.0),
            (612.0, 792.0),
            (612.0, 1800.0),
            (612.0, 792.0),
        ]
    } else {
        vec![(612.0, 792.0); 8]
    };
    let scale = if scale_frac { 1.25 } else { 1.0 };
    rt.state.sidebar = false;
    rt.state.edit.nt.open = false;
    if scale_frac {
        rt.set_viewport(WINDOW, scale);
    }
    let path = dir.join("scratch_fit.pdf");
    let tab = make_scratch_tab(&path, sizes_pdf(&sizes), rt.state.viewport, scale)?;
    let prev_active = push_scratch(rt, tab);
    settle_hard(rt);

    let res = (|| -> Result<(), String> {
        let arrange = Arrange { per_row: if two_up { 2 } else { 1 }, cover: two_up && cover, r2l: false };
        let vp = rt.state.viewport;
        let sc = rt.state.scale.max(0.1);
        rt.update(move |s, tx| {
            tx.blur();
            let Some(t) = s.tab_mut() else { return };
            let sz = t.view.layout.sizes.clone();
            let zoom = fit_zoom_of(&sz, 0, arrange, Fit::Page, vp).unwrap_or(1.0);
            t.view.fit = Fit::Page;
            t.view.per_row_locked = true;
            t.view.layout = Layout::arranged(sz, zoom, vp, sc, arrange);
            t.view.scroll = [0.0, 0.0];
            t.view.placed = true;
            t.view.viewport = vp;
        });
        settle_hard(rt);

        let vp = rt.state.viewport;
        let sc = rt.state.scale.max(0.1);
        let layout = rt.state.tab().ok_or("no scratch tab")?.view.layout.clone();
        let maxy = (layout.height - vp[1]).max(0.0);
        if maxy <= 1.0 {
            return Ok(());
        }
        let eps = 1.0 / sc + 0.01;
        let ctx = format!("fit-page(two_up={two_up}, cover={cover}, mixed={mixed}, scale={sc})");

        if !mixed {
            let mut rows = Vec::new();
            let mut i = 0;
            while i < layout.len() {
                let r = layout.row_of(i);
                rows.push(r.start);
                i = r.end;
            }
            for &start in &rows[1..] {
                press_space(rt, true, plant_drift)?;
                let got = rt.state.tab().ok_or("no tab")?.view.scroll[1];
                let want = (layout.row_tops[start] - GAP).clamp(0.0, maxy);
                let want_snapped = (want * sc).round() / sc;
                if (got - want_snapped).abs() > eps {
                    return Err(format!("{ctx}: Space to row {start} drifted: got={got:.3}, want={want_snapped:.3} (raw={want:.3})"));
                }
            }
            for &start in rows[..rows.len() - 1].iter().rev() {
                press_space(rt, false, plant_drift)?;
                let got = rt.state.tab().ok_or("no tab")?.view.scroll[1];
                let want = (layout.row_tops[start] - GAP).clamp(0.0, maxy);
                let want_snapped = (want * sc).round() / sc;
                if (got - want_snapped).abs() > eps {
                    return Err(format!("{ctx}: Shift+Space to row {start} drifted: got={got:.3}, want={want_snapped:.3} (raw={want:.3})"));
                }
            }
            let end = rt.state.tab().ok_or("no tab")?.view.scroll[1];
            if end.abs() > eps {
                return Err(format!("{ctx}: did not return to 0.0 (got {end:.3})"));
            }
        } else {
            let snap_y = |y: f32| (y.clamp(0.0, maxy) * sc).round() / sc;
            let overlap_h = (vp[1] - 40.0).max(0.0);
            // Expected next scroll offset in Fit::Page: the first row top in `down`'s direction
            // whose snapped scroll strictly progresses when within one viewport height, else the
            // 40 pt overlap step so a tall page never skips content.
            let expected_step = |rt: &Rt, last: f32, down: bool| -> f32 {
                let view = &rt.state.tab().expect("scratch tab").view;
                let mut row = layout.row_of(view.current_page(vp));
                let mut fitted = None;
                loop {
                    let target = if down { Some(row.end) } else { row.start.checked_sub(1) };
                    let Some(target) = target else { break };
                    let Some(&top) = layout.row_tops.get(target) else { break };
                    let dy = top - GAP - last;
                    let signed = if down { dy } else { -dy };
                    if !signed.is_finite() || signed > vp[1] {
                        break;
                    }
                    if signed > 0.0 {
                        let s = snap_y(last + dy);
                        if if down { s > last } else { s < last } {
                            fitted = Some(s);
                            break;
                        }
                    }
                    row = layout.row_of(target);
                }
                fitted.unwrap_or_else(|| snap_y(last + if down { overlap_h } else { -overlap_h }))
            };
            let maxy_snapped = snap_y(maxy);
            let mut last = rt.state.tab().ok_or("no tab")?.view.scroll[1];
            let mut steps = 0usize;
            while last + eps < maxy_snapped && steps < 32 {
                let want = expected_step(rt, last, true);
                press_space(rt, true, plant_drift)?;
                let now = rt.state.tab().ok_or("no tab")?.view.scroll[1];
                if now <= last {
                    return Err(format!("{ctx}: Space stalled or reversed at step {steps}: {last:.3} -> {now:.3} (maxy={maxy_snapped:.3})"));
                }
                if (now - want).abs() > eps {
                    return Err(format!("{ctx}: Space misaligned at step {steps}: {last:.3} -> {now:.3}, expected {want:.3}"));
                }
                last = now;
                steps += 1;
            }
            if last + eps < maxy_snapped {
                return Err(format!("{ctx}: Space did not reach bottom in 32 steps: {last:.3} < {maxy_snapped:.3}"));
            }
            let mut up_steps = 0usize;
            while last > eps && up_steps < 32 {
                let want = expected_step(rt, last, false);
                press_space(rt, false, plant_drift)?;
                let now = rt.state.tab().ok_or("no tab")?.view.scroll[1];
                if now >= last {
                    return Err(format!("{ctx}: Shift+Space stalled or reversed at step {up_steps}: {last:.3} -> {now:.3}"));
                }
                if (now - want).abs() > eps {
                    return Err(format!("{ctx}: Shift+Space misaligned at step {up_steps}: {last:.3} -> {now:.3}, expected {want:.3}"));
                }
                last = now;
                up_steps += 1;
            }
            if last > eps {
                return Err(format!("{ctx}: Shift+Space did not return to top in 32 steps: {last:.3}"));
            }
        }
        Ok(())
    })();

    pop_scratch(rt, prev_active);
    if scale_frac {
        rt.set_viewport(WINDOW, prev_scale);
    }
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    settle_hard(rt);
    res
}