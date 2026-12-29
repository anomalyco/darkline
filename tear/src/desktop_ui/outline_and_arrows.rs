//! Outline folding/filtering and arrow-key navigation probes for `desktop-ui`:
//! - `OutlineFoldsProbe`: nested, flat and malformed depth-1-only outlines; Expand all /
//!   Collapse all toggle transitions, accessible label changes, the folds button hidden while
//!   filtering with no gap or shift of the other tools, and tool-button geometry across sidebar
//!   widths and LTR/RTL.
//! - `ArrowNavSettingsProbe`: the Settings > General Arrow key navigation switch off to on and
//!   back on, config persistence to disk, reload, and Settings geometry.
//! - `ArrowNavScrollProbe`: Up/Down glide vs instant with smooth-scroll, Reduce Motion and
//!   arrow-key-navigation combinations.
//! - `ArrowNavPageProbe`: Left/Right page turns in LTR/RTL and single-page/spread/cover
//!   layouts read from the PDF, row-top alignment, end clamps, and disabled horizontal panning.
//! - `ArrowNavIsolationProbe`: focused Find bar, Outline filter, form text field, Settings and
//!   Reading mode never leak arrow keys to the page view.
//!
//! Planted faults mutate live runtime state: `desktop-ui-outline-toggle-noop`,
//! `desktop-ui-outline-filter-shift`, `desktop-ui-arrow-nav-ignored`,
//! `desktop-ui-arrow-nav-no-glide`, `desktop-ui-arrow-nav-steals-input`,
//! `desktop-ui-arrow-nav-rtl-reversed` and `desktop-ui-arrow-nav-unsaved`.

use super::invariants::{make_scratch_tab, pop_scratch, push_scratch, settle_hard};
use super::{FRAME, Pdf, Rt, page_text, settle, stream};
use crate::ui_geometry;
use reader_core::OutlineItem;
use reader_desktop::app;
use reader_desktop::chrome::{SIDEBAR_MAX_W, SIDEBAR_MIN_W, SIDEBAR_W};
use reader_desktop::config;
use reader_desktop::edit::{self, Panel, forms};
use reader_desktop::layout::{GAP, Layout};
use reader_desktop::rune::{Key, KeyEvent, Mods};
use reader_desktop::tab::{Fit, OutlineRow, Tab, fit_zoom_of};
use reader_desktop::{commands, i18n, outline, reading, tiles};
use std::path::Path;
use std::sync::Arc;

pub(super) const BUG_OUTLINE_TOGGLE_NOOP: &str = "desktop-ui-outline-toggle-noop";
pub(super) const BUG_OUTLINE_FILTER_SHIFT: &str = "desktop-ui-outline-filter-shift";
pub(super) const BUG_ARROW_IGNORED: &str = "desktop-ui-arrow-nav-ignored";
pub(super) const BUG_ARROW_NO_GLIDE: &str = "desktop-ui-arrow-nav-no-glide";
pub(super) const BUG_ARROW_STEALS: &str = "desktop-ui-arrow-nav-steals-input";
pub(super) const BUG_ARROW_RTL_REVERSED: &str = "desktop-ui-arrow-nav-rtl-reversed";
pub(super) const BUG_ARROW_UNSAVED: &str = "desktop-ui-arrow-nav-unsaved";

const SCRATCH_OUTLINE_FLAT: &str = "scratch_outline_flat.pdf";
const SCRATCH_OUTLINE_NESTED: &str = "scratch_outline_nested.pdf";
const SCRATCH_OUTLINE_MALFORMED: &str = "scratch_outline_malformed.pdf";
const SCRATCH_ARROW_SCROLL: &str = "scratch_arrow_scroll.pdf";
const SCRATCH_ARROW_PAGES: &str = "scratch_arrow_pages.pdf";
const SCRATCH_FORM: &str = "scratch_form_isolation.pdf";
const SCRATCH_READING: &str = "scratch_reading_isolation.pdf";

type NamedRect = (&'static str, [f32; 4]);

struct LanguageRestore {
    prev: Option<String>,
    restored: bool,
}

impl LanguageRestore {
    fn new() -> Self {
        Self { prev: config::string("language"), restored: false }
    }
    fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        config::set("language", self.prev.as_deref());
        i18n::reread();
    }
}

impl Drop for LanguageRestore {
    fn drop(&mut self) {
        self.restore();
    }
}

fn send_key(rt: &mut Rt, key: Key) {
    let ev = KeyEvent { key, mods: Mods::default() };
    rt.key(ev.clone());
    rt.frame(FRAME);
    rt.key_up(ev);
}

fn type_text(rt: &mut Rt, text: &str) -> Result<(), String> {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.invalidate();
    settle(rt);
    Ok(())
}

fn key_rect(rt: &Rt, key: &str) -> Result<[f32; 4], String> {
    if let Some((r, _)) = rt.presented(key) {
        return Ok(r);
    }
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .ok_or_else(|| format!("{key} is not laid out"))
}

fn rows_from_outline(items: &[OutlineItem]) -> Vec<OutlineRow> {
    let mut flat = Vec::new();
    OutlineItem::walk(items, &mut flat, 0);
    flat.into_iter()
        .map(|(depth, item)| OutlineRow {
            depth,
            title: item.title.clone(),
            page: item.page,
            top: item.top,
            open: item.open,
            action: item.action.clone(),
        })
        .collect()
}

fn nested_outline_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /PageMode /UseOutlines >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>");
    for (i, at) in [3, 4, 5].into_iter().enumerate() {
        p.str(at, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 9 0 R >> >> /Contents {} 0 R >>", 6 + i));
        p.str(6 + i, stream(&page_text(&format!("Page {}", i + 1)), ""));
    }
    p.str(9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.str(10, "<< /Type /Outlines /First 11 0 R /Last 16 0 R /Count 7 >>");
    p.str(11, "<< /Title (One) /Parent 10 0 R /Next 12 0 R /Dest [3 0 R /Fit] >>");
    p.str(12, "<< /Title (Two) /Parent 10 0 R /Prev 11 0 R /Next 16 0 R /First 13 0 R /Last 15 0 R /Count 3 /Dest [4 0 R /Fit] >>");
    p.str(13, "<< /Title (Two-x) /Parent 12 0 R /Next 15 0 R /First 14 0 R /Last 14 0 R /Count 1 /Dest [4 0 R /XYZ 0 500 0] >>");
    p.str(14, "<< /Title (Two-x-y) /Parent 13 0 R /Dest [5 0 R /Fit] >>");
    p.str(15, "<< /Title (Two-z) /Parent 12 0 R /Prev 13 0 R /Dest [5 0 R /Fit] >>");
    p.str(16, "<< /Title (Six) /Parent 10 0 R /Prev 12 0 R /First 17 0 R /Last 17 0 R /Count 1 /Dest [5 0 R /XYZ 0 400 0] >>");
    p.str(17, "<< /Title (Six-x) /Parent 16 0 R /Dest [5 0 R /Fit] >>");
    p.finish()
}

fn paged_pdf(n: usize, w: f64, h: f64, r2l: bool, cover: bool) -> Vec<u8> {
    let mut p = Pdf::new();
    let mut catalog = String::from("<< /Type /Catalog /Pages 2 0 R");
    if r2l {
        catalog.push_str(" /ViewerPreferences << /Direction /R2L >>");
    }
    if cover {
        catalog.push_str(" /PageLayout /TwoPageRight");
    }
    catalog.push_str(" >>");
    p.str(1, catalog);
    let kids: String = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ");
    p.str(2, format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"));
    let font = 3 + n;
    let content = font + 1;
    for i in 0..n {
        p.str(
            3 + i,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"),
        );
    }
    p.str(font, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let top = h - 64.0;
    let body = format!(
        "0.95 0.96 0.98 rg 0 0 {w} {h} re f\nBT /F1 18 Tf 44 {top} Td (Sample page text for arrow navigation.) Tj 0 -28 Td (A second line of readable text.) Tj ET\n0.8 0.2 0.2 rg 44 80 120 30 re f\n"
    );
    p.str(content, stream(&body, ""));
    p.finish()
}

fn form_scratch_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> /NeedAppearances false >> >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    for i in 0..2 {
        let annots = if i == 0 { " /Annots [7 0 R]" } else { "" };
        p.str(
            3 + i,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 800] /Resources << /Font << /Helv 6 0 R >> >> /Contents 5 0 R{annots} >>"),
        );
    }
    p.str(5, stream("0.1 0.1 0.1 rg BT /Helv 11 Tf 40 700 Td (Form scratch page) Tj ET", ""));
    p.str(6, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(7, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (note) /V () /Rect [60 600 260 634] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>");
    p.finish()
}

fn with_scratch_tab<T>(rt: &mut Rt, tab: Tab, f: impl FnOnce(&mut Rt) -> Result<T, String>) -> Result<T, String> {
    let g = push_scratch(rt, tab);
    settle_hard(rt);
    let res = f(rt);
    pop_scratch(rt, g);
    settle_hard(rt);
    res
}

fn nested_scratch_tab(dir: &Path, viewport: [f32; 2], scale: f32) -> Result<Tab, String> {
    let bytes = nested_outline_pdf();
    let path = dir.join(SCRATCH_OUTLINE_NESTED);
    std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    let mut tab = make_scratch_tab(&path, bytes, viewport, scale)?;
    let rows = rows_from_outline(&tab.doc.as_ref().ok_or("scratch nested PDF has no document")?.outline());
    if rows.len() < 7 || !rows.iter().any(|r| r.depth == 0) || !rows.iter().any(|r| r.depth == 1) || !rows.iter().any(|r| r.depth == 2) {
        return Err(format!("nested outline fixture has {} rows with depths {:?}", rows.len(), rows.iter().map(|r| r.depth).collect::<Vec<_>>()));
    }
    tab.outline = rows;
    tab.outline_loaded = true;
    tab.ov.rebuild(&tab.outline, false);
    Ok(tab)
}

fn flat_scratch_tab(dir: &Path, viewport: [f32; 2], scale: f32) -> Result<Tab, String> {
    let src = dir.join("multi.pdf");
    let bytes = std::fs::read(&src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let path = dir.join(SCRATCH_OUTLINE_FLAT);
    std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    let mut tab = make_scratch_tab(&path, bytes, viewport, scale)?;
    let rows = rows_from_outline(&tab.doc.as_ref().ok_or("scratch flat PDF has no document")?.outline());
    if rows.is_empty() || rows.iter().any(|r| r.depth != 0) {
        return Err(format!("multi.pdf outline is not flat: {} rows with depths {:?}", rows.len(), rows.iter().map(|r| r.depth).collect::<Vec<_>>()));
    }
    tab.outline = rows;
    tab.outline_loaded = true;
    tab.ov.rebuild(&tab.outline, false);
    Ok(tab)
}

fn malformed_scratch_tab(dir: &Path, viewport: [f32; 2], scale: f32) -> Result<Tab, String> {
    let src = dir.join("multi.pdf");
    let bytes = std::fs::read(&src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let path = dir.join(SCRATCH_OUTLINE_MALFORMED);
    std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    let mut tab = make_scratch_tab(&path, bytes, viewport, scale)?;
    tab.outline = vec![
        OutlineRow { depth: 1, title: "Lonely one".into(), page: Some(0), top: None, open: false, action: None },
        OutlineRow { depth: 1, title: "Lonely two".into(), page: Some(1), top: None, open: false, action: None },
        OutlineRow { depth: 1, title: "Lonely three".into(), page: Some(2), top: None, open: false, action: None },
    ];
    tab.outline_loaded = true;
    tab.ov.rebuild(&tab.outline, false);
    Ok(tab)
}

fn snapshot_tool_rects(rt: &Rt, label: &str) -> Result<Vec<NamedRect>, String> {
    let mut out = Vec::new();
    for key in ["outline-tools", "outline-find", "outline-generate", "outline-add"] {
        if !super::appearance::element_shown(rt, key) {
            return Err(format!("{label}: {key} is not shown"));
        }
        out.push((key, key_rect(rt, key)?));
    }
    Ok(out)
}

fn compare_tool_rects(before: &[NamedRect], after: &[NamedRect], label: &str) -> Result<(), String> {
    for ((k0, a), (_, b)) in before.iter().zip(after.iter()) {
        for (i, name) in ["x", "y", "w", "h"].into_iter().enumerate() {
            let d = (a[i] - b[i]).abs();
            if d > 0.05 {
                return Err(format!(
                    "{label}: {k0} {name} shifted by {d:.3} ({:.3} -> {:.3}; before {a:?}, after {b:?})",
                    a[i], b[i]
                ));
            }
        }
    }
    if before.len() != after.len() {
        return Err(format!("{label}: tool rect count changed {} -> {}", before.len(), after.len()));
    }
    Ok(())
}

/// `outline-find` and `outline-generate` sit edge to edge, with no blank gap where the folds
/// button was hidden while filtering.
fn check_find_adjacent_generate(rt: &Rt, label: &str, rtl: bool) -> Result<(), String> {
    let find = key_rect(rt, "outline-find")?;
    let generate = key_rect(rt, "outline-generate")?;
    let gap = if rtl {
        (generate[0] + generate[2] - find[0]).abs()
    } else {
        (find[0] + find[2] - generate[0]).abs()
    };
    if gap > 0.5 {
        return Err(format!(
            "{label}: outline-find {find:?} and outline-generate {generate:?} have a {gap:.3} pt gap (expected adjacent; rtl {rtl})"
        ));
    }
    Ok(())
}

/// The planted filter-shift fault: move the sidebar while filtering, shifting every tool.
fn plant_filter_shift(rt: &mut Rt) {
    let w = rt.state.sidebar_w;
    rt.state.sidebar_w = if w + 24.0 <= SIDEBAR_MAX_W { w + 24.0 } else { w - 24.0 };
    rt.invalidate();
    settle(rt);
}

fn check_tools_geometry(rt: &Rt, label: &str, folds_key: Option<&str>) -> Result<(), String> {
    let tools = key_rect(rt, "outline-tools")?;
    let sidebar = key_rect(rt, "sidebar")?;
    let mut keys = vec!["outline-find", "outline-generate", "outline-add"];
    if let Some(k) = folds_key {
        keys.push(k);
    }
    let mut got: Vec<(&str, [f32; 4])> = Vec::new();
    let inside = |c: [f32; 4], p: [f32; 4]| {
        c[0] >= p[0] - 0.5
            && c[1] >= p[1] - 0.5
            && c[0] + c[2] <= p[0] + p[2] + 0.5
            && c[1] + c[3] <= p[1] + p[3] + 0.5
    };
    for k in keys {
        if !super::appearance::element_shown(rt, k) {
            return Err(format!("{label}: tool button {k} is not shown"));
        }
        let r = key_rect(rt, k)?;
        if !inside(r, tools) {
            return Err(format!("{label}: {k} {r:?} is outside outline-tools {tools:?}"));
        }
        if !inside(r, sidebar) {
            return Err(format!("{label}: {k} {r:?} is outside sidebar {sidebar:?}"));
        }
        got.push((k, r));
    }
    for i in 0..got.len() {
        for j in (i + 1)..got.len() {
            let (ka, ra) = got[i];
            let (kb, rb) = got[j];
            let ox = (ra[0] + ra[2]).min(rb[0] + rb[2]) - ra[0].max(rb[0]);
            let oy = (ra[1] + ra[3]).min(rb[1] + rb[3]) - ra[1].max(rb[1]);
            if ox > 0.5 && oy > 0.5 {
                return Err(format!("{label}: tool buttons {ka} {ra:?} and {kb} {rb:?} overlap ({ox:.2} x {oy:.2})"));
            }
        }
    }
    Ok(())
}

fn folds_label(rt: &Rt) -> Result<String, String> {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("outline-folds"))
        .ok_or("outline-folds is not in the tree")?;
    let s = e.label.clone().or(e.accessible_name.clone()).or(e.text.clone()).unwrap_or_default();
    if s.trim().is_empty() {
        return Err("outline-folds has no accessible label or tooltip".into());
    }
    Ok(s)
}

fn verify_outline_state(rt: &Rt, label: &str, open: bool) -> Result<(), String> {
    let t = rt.state.tab().ok_or("no tab")?;
    if !t.ov.nested {
        return Err(format!("{label}: nested outline view reports nested=false"));
    }
    if open {
        if !t.ov.any_open() {
            return Err(format!("{label}: expected at least one open entry"));
        }
        if t.ov.shown.len() != t.outline.len() {
            return Err(format!("{label}: expanded outline shows {} of {} entries", t.ov.shown.len(), t.outline.len()));
        }
    } else {
        if t.ov.any_open() {
            return Err(format!("{label}: expected all entries collapsed"));
        }
        let top = t.outline.iter().enumerate().filter(|(_, r)| r.depth == 0).count();
        if t.ov.shown.len() != top || t.ov.shown.iter().any(|&r| t.outline.get(r as usize).is_none_or(|row| row.depth != 0)) {
            return Err(format!("{label}: collapsed outline shows rows {:?}, expected only the {top} depth-0 rows", t.ov.shown));
        }
    }
    Ok(())
}

fn verify_no_folds(rt: &Rt, label: &str) -> Result<(), String> {
    let t = rt.state.tab().ok_or("no tab")?;
    if t.ov.nested {
        return Err(format!("{label}: flat/malformed outline reports nested=true"));
    }
    for key in ["outline-folds", "outline-folds-room"] {
        if super::appearance::element_shown(rt, key) {
            return Err(format!("{label}: {key} is shown on an outline with no folds"));
        }
    }
    for key in ["outline-tools", "outline-find", "outline-generate", "outline-add"] {
        if !super::appearance::element_shown(rt, key) {
            return Err(format!("{label}: {key} is missing"));
        }
    }
    check_tools_geometry(rt, label, None)?;
    ui_geometry::require_clean(rt, label)?;
    Ok(())
}

fn click_outline_folds(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    let prev_open = rt.state.tab().ok_or("no tab")?.ov.open.clone();
    rt.try_click("outline-folds").map_err(|e| format!("outline-folds: {e}"))?;
    settle(rt);
    if bug == Some(BUG_OUTLINE_TOGGLE_NOOP) {
        if let Some(tab) = rt.state.tab_mut() {
            let (ov, rows) = (&mut tab.ov, &tab.outline);
            ov.open = prev_open;
            ov.refresh(rows);
        }
        rt.invalidate();
        settle(rt);
    }
    Ok(())
}

fn nested_outline_checks(rt: &mut Rt, width: f32, rtl: bool, start_collapsed: bool, bug: Option<&str>) -> Result<(), String> {
    let ctx = format!("outline/nested/w={width}/rtl={rtl}/start_collapsed={start_collapsed}");
    edit::show_panel(&mut rt.state, Panel::Outline);
    rt.invalidate();
    settle_hard(rt);
    if !rt.state.tab().ok_or("no tab")?.ov.nested {
        return Err(format!("{ctx}: outline view is not nested"));
    }
    let baseline = snapshot_tool_rects(rt, &ctx)?;
    outline::set_all(&mut rt.state, !start_collapsed);
    rt.invalidate();
    settle(rt);
    let label_a = folds_label(rt)?;
    if !start_collapsed {
        verify_outline_state(rt, &format!("{ctx}/initial-expanded"), true)?;
        check_tools_geometry(rt, &format!("{ctx}/initial-expanded"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/initial-expanded"))?;
    } else {
        verify_outline_state(rt, &format!("{ctx}/initial-collapsed"), false)?;
        check_tools_geometry(rt, &format!("{ctx}/initial-collapsed"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/initial-collapsed"))?;
    }
    click_outline_folds(rt, bug)?;
    let after_first_open = start_collapsed;
    let label_b = folds_label(rt)?;
    if label_b == label_a {
        return Err(format!("{ctx}: outline-folds label did not change after toggling ({label_a:?})"));
    }
    if after_first_open {
        verify_outline_state(rt, &format!("{ctx}/click-expand"), true)?;
        check_tools_geometry(rt, &format!("{ctx}/click-expand"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/click-expand"))?;
    } else {
        verify_outline_state(rt, &format!("{ctx}/click-collapse"), false)?;
        check_tools_geometry(rt, &format!("{ctx}/click-collapse"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/click-collapse"))?;
    }
    let expand_label = if start_collapsed { label_a.clone() } else { label_b.clone() };
    let collapse_label = if start_collapsed { label_b.clone() } else { label_a.clone() };
    click_outline_folds(rt, bug)?;
    let label_c = folds_label(rt)?;
    if label_c != label_a {
        return Err(format!("{ctx}: outline-folds label after the second toggle is {label_c:?}, expected {label_a:?}"));
    }
    if start_collapsed {
        verify_outline_state(rt, &format!("{ctx}/click-collapse-again"), false)?;
        check_tools_geometry(rt, &format!("{ctx}/click-collapse-again"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/click-collapse-again"))?;
    } else {
        verify_outline_state(rt, &format!("{ctx}/click-expand-again"), true)?;
        check_tools_geometry(rt, &format!("{ctx}/click-expand-again"), Some("outline-folds"))?;
        ui_geometry::require_clean(rt, &format!("{ctx}/click-expand-again"))?;
    }
    let after_toggles = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&baseline, &after_toggles, &format!("{ctx}/toggle-rects"))?;
    // Partial state: one root parent open while the rest starts collapsed.
    outline::set_all(&mut rt.state, false);
    rt.invalidate();
    settle(rt);
    let parent = {
        let t = rt.state.tab().ok_or("no tab")?;
        (0..t.outline.len())
            .find(|&i| t.outline[i].depth == 0 && t.ov.has_children(i))
            .ok_or_else(|| format!("{ctx}: no depth-0 parent with children to open"))?
    };
    outline::toggle(&mut rt.state, parent, true);
    rt.invalidate();
    settle(rt);
    let partial_label = folds_label(rt)?;
    if partial_label != collapse_label {
        return Err(format!("{ctx}: partially open outline label is {partial_label:?}, expected the collapse-all label {collapse_label:?}"));
    }
    {
        let t = rt.state.tab().ok_or("no tab")?;
        if !t.ov.any_open() {
            return Err(format!("{ctx}/partial: opening one parent left nothing open"));
        }
        if t.ov.shown.len() >= t.outline.len() {
            return Err(format!("{ctx}/partial: opening one parent left all rows shown ({} of {})", t.ov.shown.len(), t.outline.len()));
        }
    }
    check_tools_geometry(rt, &format!("{ctx}/partial"), Some("outline-folds"))?;
    ui_geometry::require_clean(rt, &format!("{ctx}/partial"))?;
    let partial_rects = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&baseline, &partial_rects, &format!("{ctx}/partial-rects"))?;
    click_outline_folds(rt, bug)?;
    verify_outline_state(rt, &format!("{ctx}/partial-click"), false)?;
    check_tools_geometry(rt, &format!("{ctx}/partial-click"), Some("outline-folds"))?;
    ui_geometry::require_clean(rt, &format!("{ctx}/partial-click"))?;
    let collapsed_label = folds_label(rt)?;
    if collapsed_label != expand_label {
        return Err(format!("{ctx}: label after collapsing from partial is {collapsed_label:?}, expected {expand_label:?}"));
    }
    let partial_after_rects = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&baseline, &partial_after_rects, &format!("{ctx}/partial-click-rects"))?;
    // Filter: open but empty keeps the folds button; non-empty hides it with no gap or shift.
    outline::set_all(&mut rt.state, true);
    rt.invalidate();
    settle(rt);
    verify_outline_state(rt, &format!("{ctx}/pre-filter"), true)?;
    rt.try_click("outline-find").map_err(|e| format!("{ctx}: outline-find: {e}"))?;
    settle(rt);
    if !outline::filtering(&rt.state) || rt.state.edit.ol.filter_tab.is_none() {
        return Err(format!("{ctx}: clicking outline-find did not open the filter"));
    }
    rt.update(|_, tx| tx.focus("outline-filter", true));
    settle(rt);
    if !super::appearance::element_shown(rt, "outline-filter") {
        return Err(format!("{ctx}: outline-filter field is missing"));
    }
    if !super::appearance::element_shown(rt, "outline-folds") || super::appearance::element_shown(rt, "outline-folds-room") {
        return Err(format!("{ctx}: empty open filter should keep outline-folds and hide outline-folds-room"));
    }
    check_tools_geometry(rt, &format!("{ctx}/filter-empty"), Some("outline-folds"))?;
    ui_geometry::require_clean(rt, &format!("{ctx}/filter-empty"))?;
    let filter_baseline = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&baseline, &filter_baseline, &format!("{ctx}/filter-open-rects"))?;
    type_text(rt, "x")?;
    if rt.state.edit.ol.filter.text != "x" {
        return Err(format!("{ctx}: typing in outline-filter left {:?}", rt.state.edit.ol.filter.text));
    }
    if bug == Some(BUG_OUTLINE_FILTER_SHIFT) {
        plant_filter_shift(rt);
    }
    if super::appearance::element_shown(rt, "outline-folds") {
        return Err(format!("{ctx}/filter-match: outline-folds should be hidden while filtering"));
    }
    if super::appearance::element_shown(rt, "outline-folds-room") {
        return Err(format!("{ctx}/filter-match: outline-folds-room should not exist"));
    }
    if super::appearance::element_shown(rt, "outline-none") {
        return Err(format!("{ctx}/filter-match: outline-none shown for a matching filter"));
    }
    let match_rects = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&filter_baseline, &match_rects, &format!("{ctx}/filter-match-rects"))?;
    check_find_adjacent_generate(rt, &format!("{ctx}/filter-match"), rtl)?;
    check_tools_geometry(rt, &format!("{ctx}/filter-match"), None)?;
    ui_geometry::require_clean(rt, &format!("{ctx}/filter-match"))?;
    send_key(rt, Key::Backspace);
    settle(rt);
    if !rt.state.edit.ol.filter.text.is_empty() {
        return Err(format!("{ctx}: Backspace left filter text {:?}", rt.state.edit.ol.filter.text));
    }
    type_text(rt, "zzzz")?;
    if rt.state.edit.ol.filter.text != "zzzz" {
        return Err(format!("{ctx}: typing non-matching filter left {:?}", rt.state.edit.ol.filter.text));
    }
    if bug == Some(BUG_OUTLINE_FILTER_SHIFT) {
        plant_filter_shift(rt);
    }
    if super::appearance::element_shown(rt, "outline-folds") {
        return Err(format!("{ctx}/filter-none: outline-folds should be absent while filtering"));
    }
    if super::appearance::element_shown(rt, "outline-folds-room") {
        return Err(format!("{ctx}/filter-none: outline-folds-room should not exist"));
    }
    if !super::appearance::element_shown(rt, "outline-none") {
        return Err(format!("{ctx}/filter-none: outline-none is missing for a non-matching filter"));
    }
    let none_rects = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&filter_baseline, &none_rects, &format!("{ctx}/filter-none-rects"))?;
    check_find_adjacent_generate(rt, &format!("{ctx}/filter-none"), rtl)?;
    check_tools_geometry(rt, &format!("{ctx}/filter-none"), None)?;
    ui_geometry::require_clean(rt, &format!("{ctx}/filter-none"))?;
    rt.try_click("outline-find").map_err(|e| format!("{ctx}: outline-find close: {e}"))?;
    settle(rt);
    if outline::filtering(&rt.state) || super::appearance::element_shown(rt, "outline-filter") {
        return Err(format!("{ctx}: clicking outline-find again did not close the filter"));
    }
    if !super::appearance::element_shown(rt, "outline-folds") || super::appearance::element_shown(rt, "outline-folds-room") {
        return Err(format!("{ctx}/filter-closed: outline-folds missing or room still shown after closing filter"));
    }
    let closed_rects = snapshot_tool_rects(rt, &ctx)?;
    compare_tool_rects(&filter_baseline, &closed_rects, &format!("{ctx}/filter-closed-rects"))?;
    check_tools_geometry(rt, &format!("{ctx}/filter-closed"), Some("outline-folds"))?;
    ui_geometry::require_clean(rt, &format!("{ctx}/filter-closed"))?;
    Ok(())
}

pub(super) fn outline_folds_probe(rt: &mut Rt, dir: &Path, width_idx: u8, rtl: bool, start_collapsed: bool, bug: Option<&str>) -> Result<(), String> {
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_sidebar_w = rt.state.sidebar_w;
    let prev_folds = rt.state.folds.clone();
    let prev_focus = rt.core().focused_key().map(|k| k.to_string());
    let prev_settings_open = rt.state.settings.open;
    let prev_settings_page = rt.state.settings.page_id();
    let prev_filter = rt.state.edit.ol.filter.clone();
    let prev_filter_tab = rt.state.edit.ol.filter_tab;
    let prev_selected = rt.state.edit.ol.selected;
    let prev_selected_at = rt.state.edit.ol.selected_at;
    let prev_last_revealed = rt.state.edit.ol.last_revealed;
    let prev_picks = rt.state.edit.ol.picks.clone();
    let prev_anchor = rt.state.edit.ol.anchor;
    let prev_pick_tab = rt.state.edit.ol.pick_tab;
    let prev_renaming = rt.state.edit.ol.renaming;
    let prev_name = rt.state.edit.ol.name.clone();
    let widths = [SIDEBAR_MIN_W, SIDEBAR_W, SIDEBAR_MAX_W];
    let width = widths[(width_idx as usize) % widths.len()];
    rt.state.sidebar_w = width;
    let mut lang = LanguageRestore::new();
    let res = (|| -> Result<(), String> {
        if rtl {
            config::set("language", Some("ar"));
            i18n::reread();
        }
        rt.invalidate();
        settle(rt);
        let tab = nested_scratch_tab(dir, rt.state.viewport, rt.state.scale.max(0.1))?;
        with_scratch_tab(rt, tab, |rt| nested_outline_checks(rt, width, rtl, start_collapsed, bug))?;
        let tab = flat_scratch_tab(dir, rt.state.viewport, rt.state.scale.max(0.1))?;
        with_scratch_tab(rt, tab, |rt| {
            edit::show_panel(&mut rt.state, Panel::Outline);
            rt.invalidate();
            settle_hard(rt);
            verify_no_folds(rt, &format!("outline/flat/w={width}/rtl={rtl}"))
        })?;
        let tab = malformed_scratch_tab(dir, rt.state.viewport, rt.state.scale.max(0.1))?;
        with_scratch_tab(rt, tab, |rt| {
            edit::show_panel(&mut rt.state, Panel::Outline);
            rt.invalidate();
            settle_hard(rt);
            verify_no_folds(rt, &format!("outline/malformed/w={width}/rtl={rtl}"))
        })?;
        Ok(())
    })();
    lang.restore();
    rt.state.sidebar_w = prev_sidebar_w;
    rt.state.edit.ol.filter = prev_filter;
    rt.state.edit.ol.filter_tab = prev_filter_tab;
    rt.state.edit.ol.selected = prev_selected;
    rt.state.edit.ol.selected_at = prev_selected_at;
    rt.state.edit.ol.last_revealed = prev_last_revealed;
    rt.state.edit.ol.picks = prev_picks;
    rt.state.edit.ol.anchor = prev_anchor;
    rt.state.edit.ol.pick_tab = prev_pick_tab;
    rt.state.edit.ol.renaming = prev_renaming;
    rt.state.edit.ol.name = prev_name;
    rt.state.folds = prev_folds;
    rt.state.settings.open = prev_settings_open;
    rt.state.settings.restore(&prev_settings_page);
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.update(|_, tx| match prev_focus {
        Some(k) => tx.focus(k, false),
        None => tx.blur(),
    });
    rt.invalidate();
    settle_hard(rt);
    res
}

fn config_disk_matches(label: &str, required: bool) -> Result<(), String> {
    let path = config::path().ok_or_else(|| format!("{label}: config::path() is None"))?;
    let disk = std::fs::read_to_string(&path).ok();
    let export = config::export();
    let ok = if export == "version = 1\n" && !required {
        matches!(disk.as_deref(), None | Some("") | Some("version = 1\n"))
    } else {
        disk.as_deref() == Some(export.as_str())
    };
    if !ok {
        return Err(format!("{label}: settings.toml at {} is {disk:?}, config::export() is {export:?}", path.display()));
    }
    Ok(())
}

pub(super) fn arrow_settings_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    let prev_arrow = config::switch("arrow-key-navigation");
    let prev_settings_open = rt.state.settings.open;
    let prev_settings_page = rt.state.settings.page_id();
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_focus = rt.core().focused_key().map(|k| k.to_string());
    let res = (|| -> Result<(), String> {
        if app::arrow_key_navigation() {
            app::set_arrow_key_navigation(false);
            rt.invalidate();
            settle(rt);
        }
        if !rt.state.settings.open {
            super::mod_key(rt, ',');
            settle(rt);
        }
        if !rt.state.settings.open {
            return Err("settings did not open with mod+comma".into());
        }
        if rt.state.settings.page_id() != "general" {
            rt.try_click("settings-nav-general").map_err(|e| format!("settings-nav-general: {e}"))?;
            settle(rt);
        }
        if rt.state.settings.page_id() != "general" {
            return Err(format!("Settings opened on {:?}, not general", rt.state.settings.page_id()));
        }
        super::appearance::ensure_key_visible(rt, "arrow-key-navigation-switch")?;
        ui_geometry::require_clean(rt, "arrows/settings/arrow-switch")?;
        if !super::appearance::element_shown(rt, "arrow-key-navigation-switch") {
            return Err("arrow-key-navigation-switch is not shown".into());
        }
        rt.try_click("arrow-key-navigation-switch").map_err(|e| format!("arrow-key-navigation-switch on: {e}"))?;
        settle(rt);
        if bug == Some(BUG_ARROW_UNSAVED) {
            config::set("arrow-key-navigation", None::<bool>);
        }
        if !app::arrow_key_navigation() {
            return Err("clicking arrow-key-navigation-switch on left the setting off".into());
        }
        if config::switch("arrow-key-navigation") != Some(true) {
            return Err(format!("settings.toml arrow-key-navigation is {:?}, expected Some(true)", config::switch("arrow-key-navigation")));
        }
        let problems = config::problems();
        if !problems.is_empty() {
            return Err(format!("settings.toml has problems after switching on: {problems:?}"));
        }
        config_disk_matches("arrows/settings/on-disk", true)?;
        let _ = config::reload();
        if !app::arrow_key_navigation() || config::switch("arrow-key-navigation") != Some(true) {
            return Err("arrow-key-navigation did not survive config::reload() after switching on".into());
        }
        super::appearance::ensure_key_visible(rt, "arrow-key-navigation-switch")?;
        rt.try_click("arrow-key-navigation-switch").map_err(|e| format!("arrow-key-navigation-switch off: {e}"))?;
        settle(rt);
        if app::arrow_key_navigation() {
            return Err("clicking arrow-key-navigation-switch off left the setting on".into());
        }
        if config::switch("arrow-key-navigation").is_some() {
            return Err(format!("settings.toml arrow-key-navigation is {:?}, expected removed at default", config::switch("arrow-key-navigation")));
        }
        let problems = config::problems();
        if !problems.is_empty() {
            return Err(format!("settings.toml has problems after switching off: {problems:?}"));
        }
        config_disk_matches("arrows/settings/off-disk", false)?;
        let _ = config::reload();
        if app::arrow_key_navigation() || config::switch("arrow-key-navigation").is_some() {
            return Err("arrow-key-navigation did not survive config::reload() after switching off".into());
        }
        super::appearance::ensure_key_visible(rt, "open-3d-switch")?;
        ui_geometry::require_clean(rt, "arrows/settings/open-3d-switch")?;
        Ok(())
    })();
    let _ = super::appearance::close_settings(rt);
    rt.state.settings.restore(&prev_settings_page);
    rt.state.settings.open = prev_settings_open;
    config::set("arrow-key-navigation", prev_arrow);
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.update(|_, tx| match prev_focus {
        Some(k) => tx.focus(k, false),
        None => tx.blur(),
    });
    rt.invalidate();
    settle_hard(rt);
    res
}

fn tall_scroll_tab(dir: &Path, viewport: [f32; 2], scale: f32) -> Result<Tab, String> {
    let bytes = paged_pdf(4, 612.0, 1600.0, false, false);
    let path = dir.join(SCRATCH_ARROW_SCROLL);
    std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    make_scratch_tab(&path, bytes, viewport, scale)
}

fn view_y(rt: &Rt) -> Result<f32, String> {
    Ok(rt.state.tab().ok_or("no tab")?.view.scroll[1])
}

fn view_maxy(rt: &Rt) -> Result<f32, String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    Ok((tab.view.layout.height - rt.state.viewport[1]).max(0.0))
}

fn plant_instant_scroll(rt: &mut Rt, goal: f32) -> Result<(), String> {
    let vp = rt.state.viewport;
    let tab = rt.state.tab_mut().ok_or("no tab")?;
    let maxy = (tab.view.layout.height - vp[1]).max(0.0);
    tab.view.scroll[1] = goal.clamp(0.0, maxy);
    tab.view.stop_notch();
    tab.view.stop_key_scroll();
    rt.invalidate();
    Ok(())
}

fn check_line_step(rt: &mut Rt, ctx: &str, down: bool, expected_glide: bool, bug: Option<&str>) -> Result<(), String> {
    let before = view_y(rt)?;
    let maxy = view_maxy(rt)?;
    let goal = (before + if down { 48.0 } else { -48.0 }).clamp(0.0, maxy);
    if down && !(goal > before + 1.0) {
        return Err(format!("{ctx}: no room to scroll down from {before} (maxy {maxy})"));
    }
    if !down && !(goal < before - 1.0) {
        return Err(format!("{ctx}: no room to scroll up from {before}"));
    }
    let ev = KeyEvent { key: if down { Key::Down } else { Key::Up }, mods: Mods::default() };
    rt.key(ev.clone());
    rt.frame(FRAME);
    if expected_glide && bug == Some(BUG_ARROW_NO_GLIDE) {
        plant_instant_scroll(rt, goal)?;
    }
    let after = view_y(rt)?;
    let scrolling = rt.state.tab().ok_or("no tab")?.view.key_scrolling();
    rt.key_up(ev);
    let direction = if down { "Down" } else { "Up" };
    if expected_glide {
        if !scrolling {
            return Err(format!("{ctx}: Key::{direction} first frame did not start a keyboard scroll"));
        }
        if rt.state.tab().ok_or("no tab")?.view.notching() {
            return Err(format!("{ctx}: Key::{direction} first frame started a wheel notch"));
        }
        if !(if down { after > before + 0.5 && after < goal - 0.5 } else { after < before - 0.5 && after > goal + 0.5 }) {
            return Err(format!("{ctx}: Key::{direction} from {before} went to {after}, expected strictly between {before} and {goal}"));
        }
        let mut last = after;
        let mut steps = 0;
        while rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
            if steps >= 24 {
                return Err(format!("{ctx}: Key::{direction} still scrolling after 24 frames at {last}, goal {goal}"));
            }
            rt.frame(FRAME);
            steps += 1;
            let tab = rt.state.tab().ok_or("no tab")?;
            if tab.view.notching() {
                return Err(format!("{ctx}: Key::{direction} keyboard scroll started a wheel notch on a later frame"));
            }
            let now = tab.view.scroll[1];
            let reversed = if down { now < last - 0.5 } else { now > last + 0.5 };
            let overshot = if down { now > goal + 0.5 } else { now < goal - 0.5 };
            if reversed {
                return Err(format!("{ctx}: Key::{direction} glide reversed from {last} to {now}"));
            }
            if overshot {
                return Err(format!("{ctx}: Key::{direction} glide overshot {goal}: {now}"));
            }
            last = now;
        }
        if (last - goal).abs() > 0.5 {
            return Err(format!("{ctx}: Key::{direction} glide landed at {last}, expected {goal} in {steps} frames"));
        }
    } else {
        if scrolling || rt.state.tab().ok_or("no tab")?.view.notching() {
            return Err(format!("{ctx}: Key::{direction} glided when smooth/reduced expected an instant step"));
        }
        if (after - goal).abs() > 0.5 {
            return Err(format!("{ctx}: Key::{direction} landed at {after}, expected {goal} at once"));
        }
        let mut last = after;
        for _ in 0..2 {
            rt.frame(FRAME);
            let tab = rt.state.tab().ok_or("no tab")?;
            let now = tab.view.scroll[1];
            if (now - last).abs() > 0.01 {
                return Err(format!("{ctx}: Key::{direction} non-glide moved later from {last} to {now}"));
            }
            if tab.view.notching() {
                return Err(format!("{ctx}: Key::{direction} non-glide began notching on a later frame"));
            }
            if tab.view.key_scrolling() {
                return Err(format!("{ctx}: Key::{direction} non-glide began key scrolling on a later frame"));
            }
            last = now;
        }
    }
    Ok(())
}

pub(super) fn arrow_scroll_probe(
    rt: &mut Rt,
    dir: &Path,
    smooth: bool,
    reduced_motion: bool,
    enabled: bool,
    bug: Option<&str>,
) -> Result<(), String> {
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_focus = rt.core().focused_key().map(|k| k.to_string());
    let prev_arrow = config::switch("arrow-key-navigation");
    let prev_smooth = app::smooth_scroll();
    rt.state.sidebar = false;
    rt.state.edit.nt.open = false;
    let res = (|| -> Result<(), String> {
        app::set_arrow_key_navigation(enabled);
        rt.update(|s, tx| app::set_smooth_scroll(s, smooth, tx));
        rt.set_system_reduced_motion(reduced_motion);
        rt.invalidate();
        rt.frame(FRAME);
        settle(rt);
        if app::arrow_key_navigation() != enabled {
            return Err(format!("arrow-key-navigation reads {}, expected {enabled}", app::arrow_key_navigation()));
        }
        if app::smooth_scroll() != smooth {
            return Err(format!("smooth-scroll reads {}, expected {smooth}", app::smooth_scroll()));
        }
        if rt.state.reduced_motion.get() != reduced_motion {
            return Err(format!("reduced_motion reads {}, expected {reduced_motion}", rt.state.reduced_motion.get()));
        }
        let tab = tall_scroll_tab(dir, rt.state.viewport, rt.state.scale.max(0.1))?;
        let ctx = format!("arrow-scroll(smooth={smooth},reduced={reduced_motion},enabled={enabled})");
        with_scratch_tab(rt, tab, |rt| {
            rt.update(|_, tx| tx.blur());
            rt.state.go_to_page(0, None);
            rt.invalidate();
            settle(rt);
            let expected_glide = smooth && !reduced_motion;
            check_line_step(rt, &format!("{ctx}/down"), true, expected_glide, bug)?;
            rt.state.scroll_by(0.0, 400.0);
            rt.invalidate();
            settle(rt);
            check_line_step(rt, &format!("{ctx}/up"), false, expected_glide, bug)?;
            Ok(())
        })
    })();
    rt.set_system_reduced_motion(false);
    rt.invalidate();
    rt.frame(FRAME);
    rt.update(|s, tx| app::set_smooth_scroll(s, prev_smooth, tx));
    config::set("arrow-key-navigation", prev_arrow);
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.update(|_, tx| match prev_focus {
        Some(k) => tx.focus(k, false),
        None => tx.blur(),
    });
    rt.invalidate();
    settle_hard(rt);
    res
}

fn row_step(layout: &Layout, now: usize, forward: bool) -> Option<usize> {
    let n = layout.len();
    if n == 0 || layout.arrange.grid() || now >= n {
        return None;
    }
    let row = layout.row_of(now);
    if forward {
        if row.end >= n { None } else { Some(layout.row_of(row.end).start) }
    } else if row.start == 0 {
        None
    } else {
        Some(layout.row_of(row.start - 1).start)
    }
}

fn page_key_step(
    rt: &mut Rt,
    label: &str,
    layout: &Layout,
    key: Key,
    is_right: bool,
    before_page: usize,
    before_scroll: [f32; 2],
    bug: Option<&str>,
    r2l: bool,
    enabled: bool,
    maxy: f32,
    tol: f32,
) -> Result<usize, String> {
    send_key(rt, key);
    if enabled {
        if bug == Some(BUG_ARROW_IGNORED) {
            rt.state.go_to_page(before_page, None);
        } else if r2l && bug == Some(BUG_ARROW_RTL_REVERSED) {
            rt.state.go_to_page(before_page, None);
            if let Some(t) = row_step(layout, before_page, is_right) {
                rt.state.go_to_page(t, None);
            }
        }
    }
    let vp = rt.state.viewport;
    let expect_forward = if r2l { !is_right } else { is_right };
    let want_target = row_step(layout, before_page, expect_forward);
    let want_page = want_target.unwrap_or(before_page);
    let tab = rt.state.tab().ok_or("no tab")?;
    let got_page = tab.view.current_page(vp);
    let got_scroll = tab.view.scroll;
    if got_page != want_page {
        return Err(format!("{label}: page {got_page}, expected {want_page} (before {before_page}, target {want_target:?})"));
    }
    let want_scroll = match want_target {
        Some(t) => (layout.row_tops[t] - GAP).clamp(0.0, maxy),
        None if expect_forward => before_scroll[1],
        None => (layout.row_tops[layout.row_of(before_page).start] - GAP).clamp(0.0, maxy),
    };
    if (got_scroll[1] - want_scroll).abs() > tol {
        return Err(format!(
            "{label}: scroll[1] {:.3}, expected {:.3} (before {:.3}, target {want_target:?}, tol {tol:.3})",
            got_scroll[1], want_scroll, before_scroll[1]
        ));
    }
    if tab.view.notching() {
        return Err(format!("{label}: horizontal arrow started a notch glide"));
    }
    if tab.view.key_scrolling() {
        return Err(format!("{label}: horizontal arrow started a keyboard scroll"));
    }
    Ok(want_page)
}

fn pages_scratch_tab(dir: &Path, viewport: [f32; 2], scale: f32, per_row: u8, r2l: bool, cover: bool) -> Result<Tab, String> {
    let n = if cover { 7 } else { 6 };
    let bytes = paged_pdf(n, 600.0, 800.0, r2l, cover);
    let path = dir.join(SCRATCH_ARROW_PAGES);
    std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    let mut tab = make_scratch_tab(&path, bytes, viewport, scale)?;
    tab.hints = None;
    let sizes = Arc::new(tab.doc.as_ref().ok_or("scratch paged PDF has no document")?.page_sizes_quick(&[]).0);
    let arrange = tab.arrangement(per_row);
    if per_row == 2 {
        if arrange.r2l != r2l {
            return Err(format!("PDF /Direction metadata gave r2l {}, expected {r2l}", arrange.r2l));
        }
        if arrange.cover != cover {
            return Err(format!("PDF /PageLayout metadata gave cover {}, expected {cover}", arrange.cover));
        }
    } else if tab.right_to_left() != r2l {
        return Err(format!("PDF /Direction metadata gave single-page r2l {}, expected {r2l}", tab.right_to_left()));
    }
    let zoom = fit_zoom_of(&sizes, 0, arrange, Fit::Page, viewport).unwrap_or(1.0);
    tab.view.layout = Layout::arranged(sizes, zoom, viewport, scale, arrange);
    tab.view.fit = Fit::Page;
    tab.view.per_row_locked = true;
    tab.view.placed = true;
    tab.view.viewport = viewport;
    tab.view.scroll = [(tab.view.layout.width - viewport[0]).max(0.0) * 0.5, 0.0];
    tab.view.apply_scroll(viewport, scale);
    tab.view.vis = tiles::vis_key(&tab.view, viewport, scale);
    Ok(tab)
}

pub(super) fn arrow_page_probe(
    rt: &mut Rt,
    dir: &Path,
    per_row: u8,
    r2l: bool,
    cover: bool,
    bug: Option<&str>,
) -> Result<(), String> {
    if per_row != 1 && per_row != 2 {
        return Err(format!("arrow-page: unsupported per_row {per_row}"));
    }
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_focus = rt.core().focused_key().map(|k| k.to_string());
    let prev_arrow = config::switch("arrow-key-navigation");
    rt.state.sidebar = false;
    rt.state.edit.nt.open = false;
    let res = (|| -> Result<(), String> {
        app::set_arrow_key_navigation(true);
        let scale = rt.state.scale.max(0.1);
        let tab = pages_scratch_tab(dir, rt.state.viewport, scale, per_row, r2l, cover)?;
        let ctx = format!("arrow-page(per_row={per_row},r2l={r2l},cover={cover})");
        with_scratch_tab(rt, tab, |rt| {
            rt.update(|_, tx| tx.blur());
            rt.state.go_to_page(0, None);
            rt.invalidate();
            settle(rt);
            let vp = rt.state.viewport;
            let layout = rt.state.tab().ok_or("no tab")?.view.layout.clone();
            let maxy = (layout.height - vp[1]).max(0.0);
            let tol = 1.0 / scale + 0.05;
            if layout.len() < 6 {
                return Err(format!("{ctx}: scratch layout has {} pages", layout.len()));
            }
            let forward_key = if r2l { Key::Left } else { Key::Right };
            let back_key = if r2l { Key::Right } else { Key::Left };
            let forward_right = forward_key == Key::Right;
            let back_right = back_key == Key::Right;
            if back_key == forward_key {
                return Err(format!("{ctx}: forward and back keys are the same"));
            }
            let before_page = rt.state.tab().ok_or("no tab")?.view.current_page(vp);
            if before_page != 0 {
                return Err(format!("{ctx}: initial page row is {before_page}, expected 0"));
            }
            // Back at the first row is a no-op.
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            let p = page_key_step(rt, &format!("{ctx}/back-at-start"), &layout, back_key.clone(), back_right, before_page, before_scroll, bug, r2l, true, maxy, tol)?;
            if p != before_page {
                return Err(format!("{ctx}/back-at-start: moved to page {p}, expected {before_page}"));
            }
            // Back partway down the first row returns to its top, not staying put.
            rt.state.scroll_by(0.0, 200.0);
            rt.invalidate();
            settle(rt);
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            if before_scroll[1] < 100.0 {
                return Err(format!("{ctx}/back-partway: could not scroll partway down page 0 ({before_scroll:?})"));
            }
            let before_page = rt.state.tab().ok_or("no tab")?.view.current_page(vp);
            if before_page != 0 {
                return Err(format!("{ctx}/back-partway: expected page 0 partway down, got {before_page}"));
            }
            let p = page_key_step(rt, &format!("{ctx}/back-partway"), &layout, back_key.clone(), back_right, before_page, before_scroll, bug, r2l, true, maxy, tol)?;
            if p != before_page {
                return Err(format!("{ctx}/back-partway: moved to page {p}, expected {before_page}"));
            }
            // Advance one row, then return.
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            let cur1 = page_key_step(rt, &format!("{ctx}/forward-once"), &layout, forward_key.clone(), forward_right, before_page, before_scroll, bug, r2l, true, maxy, tol)?;
            if cur1 == before_page {
                return Err(format!("{ctx}/forward-once: did not change row"));
            }
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            let back = page_key_step(rt, &format!("{ctx}/back-once"), &layout, back_key.clone(), back_right, cur1, before_scroll, bug, r2l, true, maxy, tol)?;
            if back != before_page {
                return Err(format!("{ctx}/back-once: returned to {back}, expected {before_page}"));
            }
            // Walk to the last row, verifying alignment every step.
            let mut cur = back;
            let mut steps = 0usize;
            loop {
                let Some(next) = row_step(&layout, cur, true) else { break };
                let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
                let got = page_key_step(rt, &format!("{ctx}/advance-{steps}"), &layout, forward_key.clone(), forward_right, cur, before_scroll, bug, r2l, true, maxy, tol)?;
                if got != next {
                    return Err(format!("{ctx}/advance-{steps}: page {got}, expected {next}"));
                }
                cur = got;
                steps += 1;
                if steps > layout.len() + 2 {
                    return Err(format!("{ctx}: page walk did not terminate"));
                }
            }
            // Forward at the last row is a no-op.
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            let p = page_key_step(rt, &format!("{ctx}/forward-at-end"), &layout, forward_key.clone(), forward_right, cur, before_scroll, bug, r2l, true, maxy, tol)?;
            if p != cur {
                return Err(format!("{ctx}/forward-at-end: moved from {cur} to {p}"));
            }
            // Disabled: Left/Right never turn the page.
            app::set_arrow_key_navigation(false);
            rt.state.go_to_page(0, None);
            rt.invalidate();
            settle(rt);
            let vp = rt.state.viewport;
            let before_page = rt.state.tab().ok_or("no tab")?.view.current_page(vp);
            let before_scroll = rt.state.tab().ok_or("no tab")?.view.scroll;
            for key in [Key::Right, Key::Left] {
                let ev = KeyEvent { key, mods: Mods::default() };
                rt.key(ev.clone());
                rt.frame(FRAME);
                rt.key_up(ev);
                rt.frame(FRAME);
                let tab = rt.state.tab().ok_or("no tab")?;
                if tab.view.current_page(vp) != before_page {
                    return Err(format!("{ctx}/disabled: arrow key turned page from {before_page} to {}", tab.view.current_page(vp)));
                }
                if (tab.view.scroll[1] - before_scroll[1]).abs() > tol {
                    return Err(format!("{ctx}/disabled: vertical scroll moved {:.3} -> {:.3}", before_scroll[1], tab.view.scroll[1]));
                }
                if tab.view.notching() || tab.view.key_scrolling() {
                    return Err(format!("{ctx}/disabled: arrow key started scroll motion"));
                }
            }
            rt.state.set_zoom(3.0, None);
            rt.invalidate();
            settle(rt);
            rt.state.scroll_by(-10000.0, 0.0);
            rt.invalidate();
            settle(rt);
            let (maxx, before, before_page) = {
                let tab = rt.state.tab().ok_or("no tab")?;
                (
                    (tab.view.layout.width - vp[0]).max(0.0),
                    tab.view.scroll,
                    tab.view.current_page(vp),
                )
            };
            if maxx < 100.0 {
                return Err(format!("{ctx}/disabled: zoomed view has no horizontal room (maxx {maxx})"));
            }
            let right = KeyEvent { key: Key::Right, mods: Mods::default() };
            rt.key(right.clone());
            rt.frame(FRAME);
            rt.key_up(right);
            let mut steps = 0usize;
            while rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
                if steps >= 24 {
                    return Err(format!("{ctx}/disabled: Right pan still scrolling after 24 frames at {:.3}", rt.state.tab().ok_or("no tab")?.view.scroll[0]));
                }
                rt.frame(FRAME);
                steps += 1;
            }
            let tab = rt.state.tab().ok_or("no tab")?;
            let after = tab.view.scroll;
            if after[0] <= before[0] + 1.0 || after[0] > before[0] + 48.5 {
                return Err(format!("{ctx}/disabled: Right panned x {:.3} -> {:.3} at 3x (expected about +48)", before[0], after[0]));
            }
            if (after[1] - before[1]).abs() > tol {
                return Err(format!("{ctx}/disabled: Right pan changed y {:.3} -> {:.3}", before[1], after[1]));
            }
            if tab.view.current_page(vp) != before_page || tab.view.notching() || tab.view.key_scrolling() {
                return Err(format!("{ctx}/disabled: Right pan changed page or left scroll motion active"));
            }
            let left = KeyEvent { key: Key::Left, mods: Mods::default() };
            rt.key(left.clone());
            rt.frame(FRAME);
            rt.key_up(left);
            let mut steps = 0usize;
            while rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
                if steps >= 24 {
                    return Err(format!("{ctx}/disabled: Left pan still scrolling after 24 frames at {:.3}", rt.state.tab().ok_or("no tab")?.view.scroll[0]));
                }
                rt.frame(FRAME);
                steps += 1;
            }
            let tab = rt.state.tab().ok_or("no tab")?;
            let back = tab.view.scroll;
            if (back[0] - before[0]).abs() > tol {
                return Err(format!("{ctx}/disabled: Left did not return x to {:.3}: {:.3}", before[0], back[0]));
            }
            if (back[1] - before[1]).abs() > tol || tab.view.current_page(vp) != before_page || tab.view.notching() || tab.view.key_scrolling() {
                return Err(format!("{ctx}/disabled: Left pan changed y/page or left scroll motion active"));
            }
            Ok(())
        })
    })();
    config::set("arrow-key-navigation", prev_arrow);
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.update(|_, tx| match prev_focus {
        Some(k) => tx.focus(k, false),
        None => tx.blur(),
    });
    rt.invalidate();
    settle_hard(rt);
    res
}

fn field_text(rt: &Rt, target: u8) -> String {
    match target {
        0 => rt.state.search_edit.text.clone(),
        1 => rt.state.edit.ol.filter.text.clone(),
        2 => rt.state.edit.fm.text.text.clone(),
        _ => String::new(),
    }
}

fn field_caret(rt: &Rt, target: u8) -> usize {
    match target {
        0 => rt.state.search_edit.focus,
        1 => rt.state.edit.ol.filter.focus,
        2 => rt.state.edit.fm.text.focus,
        _ => 0,
    }
}

fn check_isolation_mode(rt: &Rt, target: u8, label: &str) -> Result<(), String> {
    match target {
        0 if !rt.state.search_open => Err(format!("{label}: find bar closed")),
        1 if !outline::filtering(&rt.state) => Err(format!("{label}: outline filter closed")),
        2 if rt.state.edit.fm.focus.is_none() => Err(format!("{label}: form field lost focus")),
        3 if !rt.state.settings.open => Err(format!("{label}: Settings closed")),
        4 if !reading::active(&rt.state) => Err(format!("{label}: Reading mode closed")),
        _ => Ok(()),
    }
}

fn view_state(rt: &Rt) -> Result<(usize, [f32; 2]), String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    Ok((tab.view.current_page(rt.state.viewport), tab.view.scroll))
}

fn isolation_arrows(rt: &mut Rt, label: &str, target: u8, bug: Option<&str>, expect_text: &str, keys: &[Key]) -> Result<(), String> {
    for k in keys {
        let before = view_state(rt)?;
        let key = k.clone();
        send_key(rt, key.clone());
        let plant = bug == Some(BUG_ARROW_STEALS)
            && target <= 2
            && matches!(key.clone(), Key::Left | Key::Right | Key::Down);
        if plant {
            let vp = rt.state.viewport;
            let (n, cur) = {
                let tab = rt.state.tab().ok_or("no tab")?;
                (tab.view.layout.len(), tab.view.current_page(vp))
            };
            if n > 1 {
                let next = if cur + 1 < n { cur + 1 } else { 0 };
                rt.state.go_to_page(next, None);
            }
        }
        let after = view_state(rt)?;
        if after.0 != before.0 || (after.1[0] - before.1[0]).abs() > 0.01 || (after.1[1] - before.1[1]).abs() > 0.01 {
            return Err(format!(
                "{label}: arrow key {key:?} leaked to the page view: page/scroll {before:?} -> {after:?}"
            ));
        }
        if rt.state.tab().ok_or("no tab")?.view.notching() || rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
            return Err(format!("{label}: arrow key {key:?} started scroll motion"));
        }
        check_isolation_mode(rt, target, label)?;
        if field_text(rt, target) != expect_text {
            return Err(format!("{label}: arrow key {key:?} changed field text {:?} -> {:?}", expect_text, field_text(rt, target)));
        }
    }
    Ok(())
}

fn isolation_text_field(rt: &mut Rt, label: &str, target: u8, bug: Option<&str>) -> Result<(), String> {
    let keys = [Key::Left, Key::Right, Key::Up, Key::Down];
    if !field_text(rt, target).is_empty() {
        return Err(format!("{label}: field should start empty, has {:?}", field_text(rt, target)));
    }
    isolation_arrows(rt, &format!("{label}/empty"), target, bug, "", &keys)?;
    let base = view_state(rt)?;
    type_text(rt, "zzzz")?;
    if field_text(rt, target) != "zzzz" {
        return Err(format!("{label}: typing left field text {:?}", field_text(rt, target)));
    }
    let typed = view_state(rt)?;
    if typed.0 != base.0 || (typed.1[1] - base.1[1]).abs() > 0.01 || (typed.1[0] - base.1[0]).abs() > 0.01 {
        return Err(format!("{label}: typing moved the page view {base:?} -> {typed:?}"));
    }
    // Caret at end.
    isolation_arrows(rt, &format!("{label}/end"), target, bug, "zzzz", &keys)?;
    send_key(rt, Key::Home);
    if field_caret(rt, target) != 0 {
        return Err(format!("{label}: Home left caret at {} not 0", field_caret(rt, target)));
    }
    // Caret at start.
    isolation_arrows(rt, &format!("{label}/start"), target, bug, "zzzz", &keys)?;
    send_key(rt, Key::Home);
    send_key(rt, Key::Right);
    send_key(rt, Key::Right);
    if field_caret(rt, target) != 2 {
        return Err(format!("{label}: moving caret two right left it at {} not 2", field_caret(rt, target)));
    }
    // Caret in the middle.
    isolation_arrows(rt, &format!("{label}/middle"), target, bug, "zzzz", &keys)?;
    Ok(())
}

pub(super) fn arrow_isolation_probe(rt: &mut Rt, dir: &Path, target: u8, bug: Option<&str>) -> Result<(), String> {
    if target > 4 {
        return Err(format!("arrow-isolation: no target {target}"));
    }
    let prev_popup = rt.state.popup.take();
    let prev_own = rt.state.own_menu.take();
    let prev_layout_open = std::mem::replace(&mut rt.state.layout_open, false);
    let prev_sidebar = rt.state.sidebar;
    let prev_notes = rt.state.edit.nt.open;
    let prev_focus = rt.core().focused_key().map(|k| k.to_string());
    let prev_arrow = config::switch("arrow-key-navigation");
    let prev_smooth = app::smooth_scroll();
    let prev_search_open = rt.state.search_open;
    let prev_search_edit = rt.state.search_edit.clone();
    let prev_filter = rt.state.edit.ol.filter.clone();
    let prev_filter_tab = rt.state.edit.ol.filter_tab;
    let prev_selected = rt.state.edit.ol.selected;
    let prev_selected_at = rt.state.edit.ol.selected_at;
    let prev_last_revealed = rt.state.edit.ol.last_revealed;
    let prev_picks = rt.state.edit.ol.picks.clone();
    let prev_anchor = rt.state.edit.ol.anchor;
    let prev_pick_tab = rt.state.edit.ol.pick_tab;
    let prev_renaming = rt.state.edit.ol.renaming;
    let prev_name = rt.state.edit.ol.name.clone();
    let prev_form_focus = rt.state.edit.fm.focus;
    let prev_form_text = rt.state.edit.fm.text.clone();
    let prev_settings_open = rt.state.settings.open;
    let prev_settings_page = rt.state.settings.page_id();
    let prev_reading_docs = rt.state.reading_docs.clone();
    rt.state.sidebar = false;
    rt.state.edit.nt.open = false;
    let res = (|| -> Result<(), String> {
        app::set_arrow_key_navigation(true);
        rt.update(|s, tx| app::set_smooth_scroll(s, true, tx));
        rt.set_system_reduced_motion(false);
        rt.invalidate();
        rt.frame(FRAME);
        settle(rt);
        let scale = rt.state.scale.max(0.1);
        match target {
            0 => {
                let tab = tall_scroll_tab(dir, rt.state.viewport, scale)?;
                with_scratch_tab(rt, tab, |rt| {
                    rt.state.go_to_page(0, None);
                    rt.invalidate();
                    settle(rt);
                    rt.state.search_edit = Default::default();
                    rt.update(|s, tx| commands::open_search(s, tx));
                    settle(rt);
                    if !rt.state.search_open {
                        return Err("find bar did not open".into());
                    }
                    rt.update(|_, tx| tx.focus("search", true));
                    settle(rt);
                    isolation_text_field(rt, "isolation/find-bar", 0, bug)?;
                    commands::close_search(&mut rt.state);
                    rt.invalidate();
                    settle(rt);
                    Ok(())
                })?;
            }
            1 => {
                let tab = flat_scratch_tab(dir, rt.state.viewport, scale)?;
                with_scratch_tab(rt, tab, |rt| {
                    rt.state.go_to_page(0, None);
                    rt.update(|s, tx| outline::filter_open(s, tx));
                    rt.invalidate();
                    settle(rt);
                    if !outline::filtering(&rt.state) {
                        return Err("outline filter did not open".into());
                    }
                    rt.update(|_, tx| tx.focus("outline-filter", true));
                    settle(rt);
                    isolation_text_field(rt, "isolation/outline-filter", 1, bug)?;
                    rt.update(|s, tx| outline::filter_close(s, tx));
                    settle(rt);
                    Ok(())
                })?;
            }
            2 => {
                let path = dir.join(SCRATCH_FORM);
                let bytes = form_scratch_pdf();
                std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
                let mut tab = make_scratch_tab(&path, bytes, rt.state.viewport, scale)?;
                let (fields, _, _) = forms::load(tab.doc.as_ref().ok_or("scratch form has no document")?, &path);
                if fields.is_empty() {
                    return Err("scratch form loaded no fields".into());
                }
                tab.edit.fields = fields;
                with_scratch_tab(rt, tab, |rt| {
                    rt.state.go_to_page(0, None);
                    rt.invalidate();
                    settle_hard(rt);
                    rt.try_click("form-0-0").map_err(|e| format!("scratch form field: {e}"))?;
                    settle(rt);
                    if rt.state.edit.fm.focus.is_none() {
                        return Err("clicking the scratch form field did not focus it".into());
                    }
                    rt.update(|_, tx| tx.focus("form-text-0-0", true));
                    settle(rt);
                    isolation_text_field(rt, "isolation/form-field", 2, bug)?;
                    rt.state.edit.fm.focus = None;
                    rt.invalidate();
                    settle(rt);
                    Ok(())
                })?;
            }
            3 => {
                let tab = tall_scroll_tab(dir, rt.state.viewport, scale)?;
                with_scratch_tab(rt, tab, |rt| {
                    rt.state.go_to_page(0, None);
                    rt.invalidate();
                    settle(rt);
                    super::mod_key(rt, ',');
                    settle(rt);
                    if !rt.state.settings.open {
                        return Err("Settings did not open for isolation probe".into());
                    }
                    if rt.state.settings.page_id() != "general" {
                        rt.try_click("settings-nav-general").map_err(|e| format!("isolation/settings: settings-nav-general: {e}"))?;
                        settle(rt);
                    }
                    if rt.state.settings.page_id() != "general" {
                        return Err(format!("isolation/settings: opened {:?}, not general", rt.state.settings.page_id()));
                    }
                    let base = view_state(rt)?;
                    for key in [Key::Left, Key::Right, Key::Up, Key::Down] {
                        send_key(rt, key.clone());
                        let now = view_state(rt)?;
                        if now.0 != base.0 || (now.1[1] - base.1[1]).abs() > 0.01 || (now.1[0] - base.1[0]).abs() > 0.01 {
                            return Err(format!("isolation/settings: arrow key {key:?} changed page view {base:?} -> {now:?}"));
                        }
                        if !rt.state.settings.open {
                            return Err(format!("isolation/settings: arrow key {key:?} closed Settings"));
                        }
                        if rt.state.tab().ok_or("no tab")?.view.notching() || rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
                            return Err(format!("isolation/settings: arrow key {key:?} started scroll motion"));
                        }
                    }
                    let _ = super::appearance::close_settings(rt);
                    rt.invalidate();
                    settle(rt);
                    Ok(())
                })?;
            }
            4 => {
                let bytes = paged_pdf(2, 612.0, 800.0, false, false);
                let path = dir.join(SCRATCH_READING);
                std::fs::write(&path, &bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
                let tab = make_scratch_tab(&path, bytes, rt.state.viewport, scale)?;
                with_scratch_tab(rt, tab, |rt| {
                    rt.state.go_to_page(0, None);
                    rt.invalidate();
                    settle(rt);
                    reading::toggle(&mut rt.state);
                    rt.invalidate();
                    settle(rt);
                    if !reading::active(&rt.state) {
                        return Err("reading mode did not activate".into());
                    }
                    let mut ready = false;
                    for _ in 0..600 {
                        if rt.state.tab().is_some_and(|t| !t.reading.rows.is_empty()) {
                            ready = true;
                            break;
                        }
                        rt.frame(FRAME);
                        rt.settle_all();
                        std::thread::yield_now();
                    }
                    if !ready {
                        return Err("reading mode rows did not load".into());
                    }
                    // Clear any leftover focus (e.g. the tab strip) so bare arrows reach the
                    // window's post-control key routing instead of switching tabs.
                    rt.update(|_, tx| tx.blur());
                    settle_hard(rt);
                    let page_before = reading::current_page(&rt.state);
                    let scroll_before = rt.state.tab().ok_or("no tab")?.view.scroll;
                    for key in [Key::Left, Key::Right] {
                        send_key(rt, key.clone());
                        if !reading::active(&rt.state) {
                            return Err(format!("isolation/reading: arrow key {key:?} left reading mode"));
                        }
                        if reading::current_page(&rt.state) != page_before {
                            return Err(format!("isolation/reading: arrow key {key:?} changed current page {page_before:?} -> {:?}", reading::current_page(&rt.state)));
                        }
                        let scroll_after = rt.state.tab().ok_or("no tab")?.view.scroll;
                        if (scroll_after[0] - scroll_before[0]).abs() > 0.01 || (scroll_after[1] - scroll_before[1]).abs() > 0.01 {
                            return Err(format!("isolation/reading: arrow key {key:?} changed underlying scroll {scroll_before:?} -> {scroll_after:?}"));
                        }
                        if rt.state.tab().ok_or("no tab")?.view.notching() || rt.state.tab().ok_or("no tab")?.view.key_scrolling() {
                            return Err(format!("isolation/reading: arrow key {key:?} started scroll motion"));
                        }
                    }
                    if reading::active(&rt.state) {
                        reading::toggle(&mut rt.state);
                        rt.invalidate();
                        settle(rt);
                    }
                    if reading::active(&rt.state) {
                        return Err("isolation/reading: could not leave reading mode".into());
                    }
                    Ok(())
                })?;
            }
            _ => return Err(format!("arrow-isolation: no target {target}")),
        }
        Ok(())
    })();
    if reading::active(&rt.state) {
        reading::toggle(&mut rt.state);
    }
    if rt.state.settings.open {
        let _ = super::appearance::close_settings(rt);
    }
    rt.state.search_open = prev_search_open;
    rt.state.search_edit = prev_search_edit;
    rt.state.edit.ol.filter = prev_filter;
    rt.state.edit.ol.filter_tab = prev_filter_tab;
    rt.state.edit.ol.selected = prev_selected;
    rt.state.edit.ol.selected_at = prev_selected_at;
    rt.state.edit.ol.last_revealed = prev_last_revealed;
    rt.state.edit.ol.picks = prev_picks;
    rt.state.edit.ol.anchor = prev_anchor;
    rt.state.edit.ol.pick_tab = prev_pick_tab;
    rt.state.edit.ol.renaming = prev_renaming;
    rt.state.edit.ol.name = prev_name;
    rt.state.edit.fm.focus = prev_form_focus;
    rt.state.edit.fm.text = prev_form_text;
    rt.state.settings.open = prev_settings_open;
    rt.state.settings.restore(&prev_settings_page);
    rt.state.reading_docs = prev_reading_docs;
    rt.update(|s, tx| app::set_smooth_scroll(s, prev_smooth, tx));
    config::set("arrow-key-navigation", prev_arrow);
    rt.state.sidebar = prev_sidebar;
    rt.state.edit.nt.open = prev_notes;
    rt.state.popup = prev_popup;
    rt.state.own_menu = prev_own;
    rt.state.layout_open = prev_layout_open;
    rt.update(|_, tx| match prev_focus {
        Some(k) => tx.focus(k, false),
        None => tx.blur(),
    });
    rt.invalidate();
    settle_hard(rt);
    res
}
