//! Non-destructive view rotation through the real desktop app on Rune's headless Runtime.
//!
//! The toolbar button, its menu and the View commands turn the active tab's view by quarter turns
//! without touching the document: the button is pressed exactly while the view is turned, its
//! help names the angle, the page rectangle swaps axes at 90 and 270 degrees, the source bytes on
//! disk stay unchanged, no editor or undo step appears, and closing a rotated clean tab never asks
//! to save. The sidebar's Pages thumbnails stay in the stored PDF orientation while the view is
//! turned. A signed PDF turns too without an editor, without dirtying, and without the signed-copy
//! or closing dialogs. Search highlights, word selection and ink drawing map between canonical
//! page space and the rotated window in the right quadrant, and ink commits at canonical page
//! coordinates rather than swapped ones. Two tabs of the same file keep independent view
//! rotations. The View rotation keys are distinct from the Edit page-rotation keys.
//!
//! Planted bugs:
//! - view-rotate-marks-dirty (default): rotating the view marks the tab dirty.
//! - view-rotate-missing-highlight: the toolbar renders as upright for one frame while the view
//!   is turned, clearing the pressed state and angle help.
//! - view-rotate-tab-bleed: rotating the active tab copies its rotation to every other tab.
//! - view-rotate-broken-hit-test: pointer input in the accuracy probe uses unrotated screen
//!   coordinates, as a tool that ignored view rotation when converting pointer to page.

use super::{Desktop, FRAME, Rt, settle};
use crate::common;
use reader_core::{Point, Rect};
use reader_desktop::commands;
use reader_desktop::edit::markup::{self, Tool};
use reader_desktop::edit::{self, Panel};
use reader_desktop::keymap;
use reader_desktop::layout::Rotation;
use reader_desktop::rune::{Key, KeyEvent, KeyPlatform, Mods};
use reader_desktop::rune::rune_json::Value;
use reader_desktop::tab::Fit;
use reader_ops::edit::annots::{self, Shape};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-view-rotate";
const BUG: &str = "view-rotate-marks-dirty";
const BUG_MISSING_HIGHLIGHT: &str = "view-rotate-missing-highlight";
const BUG_TAB_BLEED: &str = "view-rotate-tab-bleed";
const BUG_BROKEN_HIT_TEST: &str = "view-rotate-broken-hit-test";
const MAIN: &str = "rotate.pdf";
const SIGNED: &str = "signed.pdf";
const WORD: &str = "RotateTarget";

fn main_pdf() -> Vec<u8> {
    let content = format!("BT /F1 24 Tf 50 520 Td (Alpha) Tj ET\nBT /F1 24 Tf 50 470 Td ({WORD}) Tj ET\n");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 620] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
    ];
    common::pdf(&objs)
}

fn signed_pdf() -> Vec<u8> {
    let content = format!("BT /F1 24 Tf 50 520 Td (Signed {WORD}) Tj ET\n");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 1 >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 620] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R /Annots [5 0 R] >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /V 6 0 R /Rect [50 60 250 120] /P 3 0 R /F 4 >>".to_string(),
        "<< /Type /Sig /ByteRange [0 10 20 10] /Contents <0102030405060708> /M (D:20260101000000Z) >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    common::pdf(&objs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    ClickRotate,
    MenuRight,
    MenuLeft,
    MenuReset,
    CmdRight,
    CmdLeft,
    CmdReset,
    FitWidth,
    FitPage,
    ZoomIn,
    ZoomOut,
    MenuProbe,
    CommandsProbe,
    SidebarProbe,
    CloseProbe,
    SignedProbe,
    AccuracyProbe,
    TabsProbe,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::ClickRotate => "click-rotate",
            Action::MenuRight => "menu-right",
            Action::MenuLeft => "menu-left",
            Action::MenuReset => "menu-reset",
            Action::CmdRight => "cmd-right",
            Action::CmdLeft => "cmd-left",
            Action::CmdReset => "cmd-reset",
            Action::FitWidth => "fit-width",
            Action::FitPage => "fit-page",
            Action::ZoomIn => "zoom-in",
            Action::ZoomOut => "zoom-out",
            Action::MenuProbe => "menu-probe",
            Action::CommandsProbe => "commands-probe",
            Action::SidebarProbe => "sidebar-probe",
            Action::CloseProbe => "close-probe",
            Action::SignedProbe => "signed-probe",
            Action::AccuracyProbe => "accuracy-probe",
            Action::TabsProbe => "tabs-probe",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    /// Expected rotation of the active main tab, in quarter turns.
    rotation: u8,
    stage: u8,
}

pub(super) struct ViewRotate;
struct ViewRotateHost;

fn wait_tab_doc(rt: &mut Rt, idx: usize) -> Result<(), String> {
    for _ in 0..600 {
        if rt.state.tabs.get(idx).is_some_and(|t| t.doc.is_some()) {
            settle(rt);
            return Ok(());
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    Err(format!("timed out opening tab {idx}"))
}

fn settle_key(rt: &mut Rt, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(FRAME);
}

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("click {key}: {e}"))?;
    settle(rt);
    Ok(())
}

fn run_command(rt: &mut Rt, id: &str) -> Result<(), String> {
    let c = commands::by_id(id).ok_or_else(|| format!("missing command {id}"))?;
    if !c.is_enabled(&rt.state) {
        return Err(format!("command {id} is not enabled"));
    }
    rt.update(move |s, tx| c.run(s, tx));
    settle(rt);
    Ok(())
}

fn viewport_rect(rt: &Rt) -> Result<[f32; 4], String> {
    rt.presented("viewport").map(|p| p.0).ok_or_else(|| "viewport is not shown".into())
}

fn page0_rect(rt: &Rt) -> Result<[f32; 4], String> {
    let els = rt.elements();
    els.iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("page-0") && e.rect[2] > 0.5 && e.rect[3] > 0.5)
        .map(|e| e.rect)
        .ok_or_else(|| "page-0 is not in the presented tree".into())
}

fn rotate_button(rt: &Rt) -> Result<([f32; 4], Option<String>), String> {
    let els = rt.elements();
    let e = els
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("rotate-view") && e.rect[2] > 0.5 && e.rect[3] > 0.5)
        .ok_or_else(|| "the rotate-view toolbar button is not presented".to_string())?;
    Ok((e.rect, e.help.clone()))
}

fn a11y_node<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| a11y_node(c, key))
}

fn a11y_pressed(rt: &Rt, key: &str) -> Option<bool> {
    let tree = rt.accessibility_json();
    let node = a11y_node(&tree, key)?;
    let states = node.get("states")?.as_array()?;
    Some(states.iter().any(|s| s.as_str() == Some("checked")))
}

fn rect_close(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (a[0] - b[0]).abs() <= tol && (a[1] - b[1]).abs() <= tol && (a[2] - b[2]).abs() <= tol && (a[3] - b[3]).abs() <= tol
}

fn find_painted_rect(rt: &Rt, page: usize, want: [f32; 4], tol: f32, label: &str) -> Result<[f32; 4], String> {
    let page_key = format!("page-{page}");
    let els = rt.elements();
    let found = els.iter().find(|e| {
        if e.exiting || e.key.as_deref() == Some(page_key.as_str()) {
            return false;
        }
        if !e.path.split('/').any(|s| s == page_key.as_str()) {
            return false;
        }
        if e.fill.a <= 0.05 {
            return false;
        }
        rect_close(e.rect, want, tol)
    });
    found
        .map(|e| e.rect)
        .ok_or_else(|| format!("{label}: no painted highlight at {want:?} inside {page_key}"))
}

fn check_disk(dir: &Path) -> Result<(), String> {
    let main = std::fs::read(dir.join(MAIN)).map_err(|e| format!("read {MAIN}: {e}"))?;
    if main != main_pdf() {
        return Err(format!("{MAIN} bytes changed on disk"));
    }
    let signed_path = dir.join(SIGNED);
    if signed_path.exists() {
        let signed = std::fs::read(&signed_path).map_err(|e| format!("read {SIGNED}: {e}"))?;
        if signed != signed_pdf() {
            return Err(format!("{SIGNED} bytes changed on disk"));
        }
    }
    Ok(())
}

fn tab_clean(rt: &Rt) -> Result<(), String> {
    let tab = rt.state.tab().ok_or("no active tab")?;
    if tab.edit.dirty() {
        return Err("view rotation marked the tab dirty".into());
    }
    if edit::has_editor(&rt.state, rt.state.active) {
        return Err("an editor was created unexpectedly".into());
    }
    if edit::can_undo(&rt.state) {
        return Err("an undo step was created unexpectedly".into());
    }
    if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
        return Err("the unsaved-changes closing dialog is open".into());
    }
    if rt.find("signed-save-dialog").is_some() {
        return Err("the signed-copy dialog is open".into());
    }
    Ok(())
}

fn ensure_upright_main(rt: &mut Rt) -> Result<(), String> {
    if rt.state.tabs.len() != 1 {
        return Err(format!("expected one open tab, have {}", rt.state.tabs.len()));
    }
    {
        let tab = rt.state.tab().ok_or("no active tab")?;
        if tab.doc.is_none() || !tab.path.ends_with(MAIN) {
            return Err("the active tab is not the main fixture".into());
        }
    }
    if !rt.state.view_rotation().is_zero() {
        run_command(rt, "reset-view-rotation")?;
    }
    if !rt.state.view_rotation().is_zero() {
        return Err("view rotation could not be reset".into());
    }
    if rt.state.search_open {
        rt.update(|s, _| commands::close_search(s));
        settle(rt);
    }
    if let Some(t) = rt.state.tab_mut() {
        t.view.selection = None;
    }
    rt.state.fit(Fit::Page);
    settle(rt);
    if rt.state.edit.mk.tool != Tool::Select {
        markup::set_tool(&mut rt.state, Tool::Select);
        settle(rt);
    }
    Ok(())
}

fn bleed_tabs(rt: &mut Rt, rotation: Rotation) {
    let vp = rt.state.viewport;
    let scale = rt.state.scale;
    let active = rt.state.active;
    for i in 0..rt.state.tabs.len() {
        if i != active && rt.state.tabs[i].doc.is_some() {
            rt.state.tabs[i].view.set_rotation(rotation, vp, scale);
        }
    }
    rt.invalidate();
    settle(rt);
}

fn internal_rotation_faults(rt: &mut Rt, before: Rotation, now: Rotation, bug: Option<&str>) -> Result<(), String> {
    if now == before {
        return Ok(());
    }
    if bug == Some(BUG_TAB_BLEED) {
        bleed_tabs(rt, now);
    }
    if bug == Some(BUG) {
        if let Some(t) = rt.state.tab_mut() {
            t.edit.untitled = true;
        }
        rt.invalidate();
        rt.frame(FRAME);
    }
    Ok(())
}

fn plant_missing_highlight(rt: &mut Rt) -> Result<(), String> {
    let rot = rt.state.tab().ok_or("no tab")?.view.rotation();
    if rot.is_zero() {
        return Ok(());
    }
    if let Some(t) = rt.state.tab_mut() {
        t.view.layout.rotation = Rotation::Cw0;
    }
    rt.invalidate();
    rt.frame(FRAME);
    if let Some(t) = rt.state.tab_mut() {
        t.view.layout.rotation = rot;
    }
    Ok(())
}

fn outer_rotation_faults(rt: &mut Rt, before: Rotation, now: Rotation, bug: Option<&str>) -> Result<(), String> {
    if now == before {
        return Ok(());
    }
    internal_rotation_faults(rt, before, now, bug)?;
    if bug == Some(BUG_MISSING_HIGHLIGHT) && !now.is_zero() {
        plant_missing_highlight(rt)?;
    }
    Ok(())
}

fn rotate_toolbar_with_faults(rt: &mut Rt, bug: Option<&str>) -> Result<Rotation, String> {
    let before = rt.state.view_rotation();
    click(rt, "rotate-view")?;
    let now = rt.state.view_rotation();
    let expected = before.turn(90);
    if now != expected {
        return Err(format!(
            "rotate-view advanced {} to {}, expected {}",
            before.degrees(),
            now.degrees(),
            expected.degrees()
        ));
    }
    internal_rotation_faults(rt, before, now, bug)?;
    Ok(now)
}

fn rotate_command_with_faults(rt: &mut Rt, id: &str, bug: Option<&str>) -> Result<Rotation, String> {
    let before = rt.state.view_rotation();
    run_command(rt, id)?;
    let now = rt.state.view_rotation();
    internal_rotation_faults(rt, before, now, bug)?;
    Ok(now)
}

fn set_active_rotation(rt: &mut Rt, target: Rotation, bug: Option<&str>) -> Result<(), String> {
    for _ in 0..4 {
        if rt.state.view_rotation() == target {
            return Ok(());
        }
        let before = rt.state.view_rotation();
        rotate_command_with_faults(rt, "rotate-view-right", bug)?;
        if rt.state.view_rotation() == before {
            return Err("rotate-view-right did not turn the view".into());
        }
    }
    if rt.state.view_rotation() != target {
        return Err(format!(
            "could not turn the view to {}, at {}",
            target.degrees(),
            rt.state.view_rotation().degrees()
        ));
    }
    Ok(())
}

fn open_rotate_menu(rt: &mut Rt) -> Result<(), String> {
    if rt.state.own_menu.is_some() {
        return Err("a menu was already open before opening the rotation menu".into());
    }
    click(rt, "rotate-view-arrow")?;
    for _ in 0..12 {
        if rt.find("own-menu-right").is_some() {
            return Ok(());
        }
        rt.frame(FRAME);
    }
    Err("the rotation menu did not open with Right".into())
}

fn window_at(rt: &Rt, page: usize, pt: [f32; 2]) -> Result<(f32, f32), String> {
    let vp = viewport_rect(rt)?;
    let t = rt.state.tab().ok_or("no tab")?;
    let p = t.view.layout.to_view(page, Point::new(pt[0], pt[1]));
    Ok((vp[0] + p.x - t.view.scroll[0], vp[1] + p.y - t.view.scroll[1]))
}

fn wait_search(rt: &mut Rt, query: &str) -> Result<(), String> {
    for _ in 0..900 {
        let ready = {
            let s = &rt.state;
            s.tab().is_some_and(|t| {
                t.search.query.as_str() == query
                    && t.search.done
                    && t.search.current.is_some()
                    && !t.search.hits_on(0).is_empty()
            })
        };
        if ready {
            settle(rt);
            return Ok(());
        }
        if let Some(e) = rt.state.tab().and_then(|t| t.search.error.clone()) {
            return Err(format!("search failed: {e}"));
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    Err(format!("search for {query:?} did not finish"))
}

fn word_bbox(rt: &Rt, word: &str) -> Result<Rect, String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    let doc = tab.doc.as_ref().ok_or("no document")?;
    let tp = doc.text_page(0).map_err(|e| format!("text page: {e}"))?;
    for w in &tp.words {
        let text: String = tp.chars[w.chars.clone()].iter().map(|c| c.c).collect();
        if text == word {
            return Ok(w.bbox);
        }
    }
    Err(format!("word {word:?} not found on page 0"))
}

fn quadrant(p: Point, size: reader_core::Size) -> (bool, bool) {
    (p.x > size.w * 0.5, p.y > size.h * 0.5)
}

fn check_rotated_centers(
    rotation: Rotation,
    raw: reader_core::Size,
    zoom: f32,
    canonical_center: Point,
    local_center: Point,
    label: &str,
) -> Result<(), String> {
    let canonical_q = quadrant(canonical_center, raw);
    if canonical_q != (false, false) {
        return Err(format!("{label}: fixture word is not in the canonical top-left quadrant: {canonical_center:?}"));
    }
    let display = rotation.to_display(canonical_center, raw);
    let want = Point::new(display.x * zoom, display.y * zoom);
    if (local_center.x - want.x).abs() > 3.5 || (local_center.y - want.y).abs() > 3.5 {
        return Err(format!(
            "{label}: rendered center {local_center:?} does not match rotated canonical center {want:?} at {} degrees",
            rotation.degrees()
        ));
    }
    let display_size = rotation.size(raw);
    let scaled_size = reader_core::Size::new(display_size.w * zoom, display_size.h * zoom);
    let got_q = quadrant(local_center, scaled_size);
    let want_q = match rotation {
        Rotation::Cw0 => (false, false),
        Rotation::Cw90 => (true, false),
        Rotation::Cw180 => (true, true),
        Rotation::Cw270 => (false, true),
    };
    if got_q != want_q {
        return Err(format!(
            "{label}: rendered quadrant {got_q:?} is not the rotated quadrant {want_q:?} at {} degrees",
            rotation.degrees()
        ));
    }
    Ok(())
}

fn menu_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    open_rotate_menu(rt)?;
    if rt.find("own-menu-right").is_none() || rt.find("own-menu-left").is_none() {
        return Err("rotation menu is missing right or left".into());
    }
    if rt.find("own-menu-reset").is_some() {
        return Err("rotation menu offers Reset while the view is upright".into());
    }
    let before = rt.state.view_rotation();
    click(rt, "own-menu-right")?;
    let now = rt.state.view_rotation();
    if now != Rotation::Cw90 {
        return Err(format!("menu Right left rotation at {} degrees", now.degrees()));
    }
    if rt.state.own_menu.is_some() {
        return Err("rotation menu stayed open after Right".into());
    }
    internal_rotation_faults(rt, before, now, bug)?;
    tab_clean(rt)?;

    open_rotate_menu(rt)?;
    if rt.find("own-menu-reset").is_none() {
        return Err("rotation menu has no Reset at 90 degrees".into());
    }
    click(rt, "own-menu-left")?;
    if rt.state.view_rotation() != Rotation::Cw0 {
        return Err(format!("menu Left did not return upright, at {} degrees", rt.state.view_rotation().degrees()));
    }
    if rt.state.own_menu.is_some() {
        return Err("rotation menu stayed open after Left".into());
    }
    tab_clean(rt)?;

    rotate_toolbar_with_faults(rt, bug)?;
    if rt.state.view_rotation() != Rotation::Cw90 {
        return Err("toolbar rotation did not reach 90 degrees for menu Reset".into());
    }
    open_rotate_menu(rt)?;
    if rt.find("own-menu-reset").is_none() {
        return Err("rotation menu has no Reset before resetting".into());
    }
    click(rt, "own-menu-reset")?;
    if rt.state.view_rotation() != Rotation::Cw0 {
        return Err(format!("menu Reset left rotation at {} degrees", rt.state.view_rotation().degrees()));
    }
    if rt.state.own_menu.is_some() {
        return Err("rotation menu stayed open after Reset".into());
    }
    tab_clean(rt)?;
    Ok(())
}

fn commands_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    const IDS: [&str; 5] = ["rotate-view-right", "rotate-view-left", "rotate-right", "rotate-left", "reset-view-rotation"];
    let cmds: Vec<&'static commands::Command> = IDS
        .iter()
        .map(|id| commands::by_id(id).ok_or_else(|| format!("missing command {id}")))
        .collect::<Result<_, _>>()?;
    let (vr, vl, er, el, reset) = (cmds[0], cmds[1], cmds[2], cmds[3], cmds[4]);
    if vr.menu() != "View" || vl.menu() != "View" || reset.menu() != "View" {
        return Err(format!(
            "view rotation commands are in menus {:?}, {:?}, {:?}, expected View",
            vr.menu(),
            vl.menu(),
            reset.menu()
        ));
    }
    if er.menu() != "Edit" || el.menu() != "Edit" {
        return Err(format!("permanent page rotation commands are in menus {:?}, {:?}, expected Edit", er.menu(), el.menu()));
    }
    for p in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
        let view_chords = [keymap::defaults(vr, p), keymap::defaults(vl, p)];
        let edit_chords = [keymap::defaults(er, p), keymap::defaults(el, p)];
        for (i, chords) in view_chords.iter().enumerate() {
            if chords.is_empty() {
                return Err(format!("view rotation command {i} has no default chord on {p:?}"));
            }
            for ch in chords {
                if keymap::reserved(ch, p).is_some() {
                    return Err(format!("view rotation chord {ch} is reserved on {p:?}"));
                }
                for (j, edit) in edit_chords.iter().enumerate() {
                    if edit.iter().any(|other| other.same_keys(ch, p)) {
                        return Err(format!(
                            "view rotation chord {ch} for command {i} equals Edit rotation command {j} on {p:?}"
                        ));
                    }
                }
            }
        }
    }
    if er.tool.is_none() || el.tool.is_none() {
        return Err("rotate-right/rotate-left are not the Edit page-rotation tools".into());
    }

    ensure_upright_main(rt)?;
    let left = rotate_command_with_faults(rt, "rotate-view-left", bug)?;
    if left != Rotation::Cw270 {
        return Err(format!("rotate-view-left from upright gave {} degrees", left.degrees()));
    }
    tab_clean(rt)?;
    check_disk(rt.state.tab().ok_or("no tab")?.path.parent().ok_or("no parent")?)?;

    let before = rt.state.view_rotation();
    run_command(rt, "reset-view-rotation")?;
    let now = rt.state.view_rotation();
    if !now.is_zero() {
        return Err(format!("reset-view-rotation left rotation at {} degrees", now.degrees()));
    }
    internal_rotation_faults(rt, before, now, bug)?;
    tab_clean(rt)?;

    let right = rotate_command_with_faults(rt, "rotate-view-right", bug)?;
    if right != Rotation::Cw90 {
        return Err(format!("rotate-view-right from upright gave {} degrees", right.degrees()));
    }
    tab_clean(rt)?;
    if rt.state.tab().is_some_and(|t| t.edit.dirty()) || edit::has_editor(&rt.state, rt.state.active) {
        return Err("rotate-view-right dirtied the tab or opened an editor".into());
    }
    let before = rt.state.view_rotation();
    run_command(rt, "reset-view-rotation")?;
    let now = rt.state.view_rotation();
    if !now.is_zero() {
        return Err("reset-view-rotation did not reset rotate-view-right".into());
    }
    internal_rotation_faults(rt, before, now, bug)?;
    tab_clean(rt)?;

    // The Edit rotation command does change the document; the View command does not.
    run_command(rt, "rotate-right")?;
    if !edit::has_editor(&rt.state, rt.state.active) || !rt.state.tab().is_some_and(|t| t.edit.dirty()) || !edit::can_undo(&rt.state) {
        return Err("rotate-right (Edit) did not edit the document".into());
    }
    rt.update(|s, _| edit::undo(s));
    settle(rt);
    if edit::can_undo(&rt.state) || rt.state.tab().is_some_and(|t| t.edit.dirty()) {
        return Err("undoing the Edit rotation did not restore a clean document".into());
    }
    if let Some(t) = rt.state.tab_mut() {
        t.edit.editor = None;
    }
    rt.invalidate();
    settle(rt);
    rt.state.fit(Fit::Page);
    settle(rt);
    tab_clean(rt)?;
    check_disk(rt.state.tab().ok_or("no tab")?.path.parent().ok_or("no parent")?)?;
    Ok(())
}

fn find_thumb_rect(rt: &Rt, page: usize) -> Option<[f32; 4]> {
    let key = format!("p{page}");
    let els = rt.elements();
    let mut first = None;
    for e in els.iter() {
        if e.exiting || e.key.as_deref() != Some("thumb") || e.rect[2] <= 0.5 || e.rect[3] <= 0.5 {
            continue;
        }
        if e.path.split('/').any(|s| s == key.as_str()) {
            return Some(e.rect);
        }
        if first.is_none() {
            first = Some(e.rect);
        }
    }
    first
}

fn sidebar_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    let now = rotate_toolbar_with_faults(rt, bug)?;
    if now != Rotation::Cw90 {
        return Err(format!("toolbar rotation gave {} degrees before sidebar check", now.degrees()));
    }
    tab_clean(rt)?;
    if !edit::pages::open(&rt.state) {
        edit::show_panel(&mut rt.state, Panel::Pages);
        rt.invalidate();
        settle(rt);
    }
    if !edit::pages::open(&rt.state) {
        return Err("the Pages sidebar did not open".into());
    }
    let raw = {
        let t = rt.state.tab().ok_or("no tab")?;
        if t.view.layout.rotation != Rotation::Cw90 {
            return Err("the layout is not rotated while checking thumbnails".into());
        }
        *t.view.layout.sizes.get(0).ok_or("page 0 size missing")?
    };
    if !(raw.w < raw.h) {
        return Err(format!("stored page size is not portrait at 90 degrees: {raw:?}"));
    }
    let mut thumb = None;
    for _ in 0..180 {
        if let Some(r) = find_thumb_rect(rt, 0) {
            thumb = Some(r);
            break;
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    let rect = thumb.ok_or("page 0 thumbnail was not presented")?;
    if !(rect[2] < rect[3]) {
        return Err(format!("Pages thumbnail rotated with the view: rect={rect:?} at 90 degrees"));
    }
    let want_ratio = raw.w / raw.h;
    let got_ratio = rect[2] / rect[3];
    if (got_ratio - want_ratio).abs() > 0.02 * want_ratio {
        return Err(format!("Pages thumbnail ratio {got_ratio:.3} is not stored ratio {want_ratio:.3}"));
    }
    if edit::pages::open(&rt.state) {
        edit::toggle_sidebar(&mut rt.state);
        rt.invalidate();
        settle(rt);
    }
    if edit::pages::open(&rt.state) {
        return Err("the Pages sidebar did not close".into());
    }
    let before = rt.state.view_rotation();
    run_command(rt, "reset-view-rotation")?;
    let now = rt.state.view_rotation();
    if !now.is_zero() {
        return Err("reset-view-rotation did not clear rotation after sidebar check".into());
    }
    internal_rotation_faults(rt, before, now, bug)?;
    tab_clean(rt)?;
    Ok(())
}

fn close_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    let now = rotate_toolbar_with_faults(rt, bug)?;
    if now != Rotation::Cw90 {
        return Err(format!("toolbar rotation gave {} degrees before closing", now.degrees()));
    }
    tab_clean(rt)?;
    let idx = rt.state.active;
    rt.state.close_tab(idx);
    settle(rt);
    if !rt.state.tabs.is_empty() {
        return Err(format!(
            "closing a rotated clean tab left {} tab(s), closing={:?}",
            rt.state.tabs.len(),
            rt.state.edit.closing
        ));
    }
    if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
        return Err("closing a rotated clean tab opened the unsaved-changes dialog".into());
    }
    Ok(())
}

fn close_probe_reopen(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    rt.state.open_path(dir.join(MAIN));
    wait_tab_doc(rt, 0)?;
    if rt.state.tabs.len() != 1 {
        return Err(format!("reopening the fixture left {} tabs", rt.state.tabs.len()));
    }
    ensure_upright_main(rt)?;
    tab_clean(rt)?;
    Ok(())
}

fn signed_probe(rt: &mut Rt, dir: &Path, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    let main_rotation = rt.state.tabs[0].view.rotation();
    let base_tabs = rt.state.tabs.len();
    let main_path = rt.state.tabs[0].path.clone();
    rt.state.open_path(dir.join(SIGNED));
    wait_tab_doc(rt, base_tabs)?;
    if rt.state.tabs.len() != base_tabs + 1 {
        return Err("signed fixture did not open in a new tab".into());
    }
    if rt.state.active != base_tabs {
        rt.state.activate(base_tabs);
        settle(rt);
    }
    let mut signed = false;
    for _ in 0..900 {
        if rt.find("signed-notice").is_some() {
            signed = true;
            break;
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    if !signed {
        return Err("the signed fixture did not show the signed notice".into());
    }
    if edit::has_editor(&rt.state, rt.state.active) {
        return Err("opening the signed PDF created an editor".into());
    }
    tab_clean(rt)?;
    check_disk(dir)?;
    for _ in 0..4 {
        let before = rt.state.view_rotation();
        let now = rotate_toolbar_with_faults(rt, bug)?;
        if now != before.turn(90) {
            return Err("signed view rotation did not advance a quarter turn".into());
        }
        if edit::has_editor(&rt.state, rt.state.active) {
            return Err("rotating the signed PDF created an editor".into());
        }
        if rt.state.tab().is_none_or(|t| t.edit.dirty()) {
            return Err("rotating the signed PDF dirtied it".into());
        }
        if edit::can_undo(&rt.state) {
            return Err("rotating the signed PDF added an undo step".into());
        }
        if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
            return Err("rotating the signed PDF opened the closing dialog".into());
        }
        if rt.find("signed-save-dialog").is_some() {
            return Err("rotating the signed PDF opened the signed-copy dialog".into());
        }
        if rt.find("signed-notice").is_none() {
            return Err("the signed notice vanished after rotation".into());
        }
        if rt.state.tabs.first().map(|t| t.view.rotation()) != Some(main_rotation) {
            return Err("rotating the signed tab changed the other tab's rotation".into());
        }
        check_disk(dir)?;
    }
    if !rt.state.view_rotation().is_zero() {
        return Err(format!("four quarter turns did not return upright: {}", rt.state.view_rotation().degrees()));
    }
    let tabs_before = rt.state.tabs.len();
    rt.state.close_tab(base_tabs);
    settle(rt);
    if rt.state.tabs.len() != tabs_before - 1 {
        return Err(format!(
            "signed tab did not close cleanly: {} tab(s), closing={:?}",
            rt.state.tabs.len(),
            rt.state.edit.closing
        ));
    }
    if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
        return Err("closing the signed PDF opened the closing dialog".into());
    }
    if rt.find("signed-save-dialog").is_some() {
        return Err("closing the signed PDF opened the signed-copy dialog".into());
    }
    check_disk(dir)?;
    if rt.state.active != 0 {
        rt.state.activate(0);
        settle(rt);
    }
    if rt.state.tabs.len() != base_tabs || rt.state.tabs.first().is_none_or(|t| t.path != main_path) {
        return Err("closing the signed tab did not leave the main tab".into());
    }
    ensure_upright_main(rt)?;
    tab_clean(rt)?;
    Ok(())
}

fn accuracy_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    let rounds = [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270];
    for expected in rounds {
        let before = rt.state.view_rotation();
        let now = rotate_toolbar_with_faults(rt, bug)?;
        if now != expected || now != before.turn(90) {
            return Err(format!(
                "accuracy rotation reached {} degrees, expected {}",
                now.degrees(),
                expected.degrees()
            ));
        }
        rt.state.fit(Fit::Page);
        settle(rt);
        tab_clean(rt)?;

        // Search for the known word through the real Find bar.
        rt.update(commands::open_search);
        settle(rt);
        if !rt.state.search_open {
            return Err("the Find bar did not open".into());
        }
        settle_key(rt, Key::Text(WORD.to_string()), Mods::default());
        settle(rt);
        wait_search(rt, WORD)?;
        let (hit_rect, count) = {
            let tab = rt.state.tab().ok_or("no tab during search")?;
            if tab.search.pages.get(&0).copied() != Some(1) {
                return Err(format!("search for {WORD:?} found {} hits on page 0, expected 1", tab.search.pages.get(&0).copied().unwrap_or(0)));
            }
            let hits = tab.search.hits_on(0);
            let h = hits.first().ok_or("search produced no resolved rectangle")?;
            let r = *h.rects.first().ok_or("search hit has no rectangle")?;
            (r, hits.len())
        };
        if count != 1 {
            return Err(format!("expected one resolved hit on page 0, got {count}"));
        }
        let canonical_center = hit_rect.center();
        let (raw, zoom, local, display_layout, round_trip) = {
            let tab = rt.state.tab().ok_or("no tab for layout check")?;
            let raw = *tab.view.layout.sizes.get(0).ok_or("raw page size missing")?;
            let zoom = tab.view.layout.zoom;
            let local = tab.view.layout.rect_to_local(0, hit_rect);
            let display_layout = expected.rect_to_display(hit_rect, raw);
            let v = tab.view.layout.to_view(0, canonical_center);
            let (pg, back) = tab.view.layout.to_page(v);
            (raw, zoom, local, display_layout, (pg, back))
        };
        if round_trip.0 != 0
            || (round_trip.1.x - canonical_center.x).abs() > 0.1
            || (round_trip.1.y - canonical_center.y).abs() > 0.1
        {
            return Err(format!(
                "layout to_view/to_page failed to round-trip canonical center {canonical_center:?} at {} degrees: page {} point {:?}",
                expected.degrees(),
                round_trip.0,
                round_trip.1
            ));
        }
        if (local.x0 - display_layout.x0 * zoom).abs() > 0.1
            || (local.y0 - display_layout.y0 * zoom).abs() > 0.1
            || (local.x1 - display_layout.x1 * zoom).abs() > 0.1
            || (local.y1 - display_layout.y1 * zoom).abs() > 0.1
        {
            return Err(format!(
                "rect_to_local {local:?} does not match rotated display rect {display_layout:?} scaled by {zoom} at {} degrees",
                expected.degrees()
            ));
        }
        let page0 = page0_rect(rt)?;
        let want_local = local.inflate(1.0, 1.0);
        let want = [page0[0] + want_local.x0, page0[1] + want_local.y0, want_local.width(), want_local.height()];
        let painted = find_painted_rect(rt, 0, want, 3.0, "search highlight")?;
        let local_center = Point::new(
            painted[0] - page0[0] + painted[2] * 0.5,
            painted[1] - page0[1] + painted[3] * 0.5,
        );
        check_rotated_centers(expected, raw, zoom, canonical_center, local_center, "search highlight")?;
        rt.update(|s, _| commands::close_search(s));
        settle(rt);
        if rt.state.search_open || rt.state.tab().is_some_and(|t| !t.search.query.is_empty()) {
            return Err("closing Find did not clear the search".into());
        }

        // Double-click the word's canonical center mapped through layout.to_view.
        let word_rect = word_bbox(rt, WORD)?;
        let word_center = word_rect.center();
        if (word_center.x - canonical_center.x).abs() > 2.0 || (word_center.y - canonical_center.y).abs() > 2.0 {
            return Err(format!("search hit center {canonical_center:?} disagrees with word bbox center {word_center:?}"));
        }
        let (wx, wy) = window_at(rt, 0, [word_center.x, word_center.y])?;
        let vp = viewport_rect(rt)?;
        if wx < vp[0] || wx > vp[0] + vp[2] || wy < vp[1] || wy > vp[1] + vp[3] {
            return Err(format!("word center maps to window ({wx:.1},{wy:.1}) outside viewport {vp:?}"));
        }
        rt.pointer_move(wx, wy);
        rt.frame(0.6);
        rt.pointer_down(wx, wy);
        rt.frame(FRAME);
        rt.pointer_up(wx, wy);
        rt.frame(FRAME);
        rt.pointer_down(wx, wy);
        rt.frame(FRAME);
        rt.pointer_up(wx, wy);
        settle(rt);
        let selection = rt.state.tab().and_then(|t| t.view.selection).ok_or_else(|| {
            format!("double-click on the rotated word center selected nothing at {} degrees", expected.degrees())
        })?;
        let doc = rt.state.tab().and_then(|t| t.doc.clone()).ok_or("no doc after selection")?;
        let selected = doc.selection_text(&selection).map_err(|e| format!("selection text: {e}"))?;
        if selected.trim() != WORD {
            return Err(format!(
                "double-click on the rotated word selected {selected:?}, expected {WORD:?} at {} degrees",
                expected.degrees()
            ));
        }
        let tp = doc.text_page(0).map_err(|e| format!("text page for selection: {e}"))?;
        let range = selection.page_range(0, tp.chars.len()).ok_or("selection has no range on page 0")?;
        let sel_rects = tp.range_rects(range);
        if sel_rects.is_empty() {
            return Err("selection produced no highlight rectangles".into());
        }
        let page0 = page0_rect(rt)?;
        for rect in sel_rects {
            let local = {
                let tab = rt.state.tab().ok_or("no tab for selection layout")?;
                tab.view.layout.rect_to_local(0, rect)
            };
            let want = [page0[0] + local.x0, page0[1] + local.y0, local.width(), local.height()];
            let painted = find_painted_rect(rt, 0, want, 3.0, "selection highlight")?;
            let local_center = Point::new(
                painted[0] - page0[0] + painted[2] * 0.5,
                painted[1] - page0[1] + painted[3] * 0.5,
            );
            check_rotated_centers(expected, raw, zoom, rect.center(), local_center, "selection highlight")?;
        }
        if let Some(t) = rt.state.tab_mut() {
            t.view.selection = None;
        }
        rt.invalidate();
        settle(rt);

        // Draw an ink segment in canonical page coordinates mapped through layout.to_view.
        click(rt, "tool-draw")?;
        if rt.state.edit.mk.tool != Tool::Ink {
            return Err(format!(
                "Draw tool did not arm Ink at {} degrees: {:?}",
                expected.degrees(),
                Some(rt.state.edit.mk.tool)
            ));
        }
        let segment = [[100.0f32, 120.0f32], [220.0f32, 120.0f32]];
        let (sx, sy) = window_at(rt, 0, segment[0])?;
        let (ex, ey) = window_at(rt, 0, segment[1])?;
        let vp = viewport_rect(rt)?;
        for (x, y) in [(sx, sy), (ex, ey)] {
            if x < vp[0] || x > vp[0] + vp[2] || y < vp[1] || y > vp[1] + vp[3] {
                return Err(format!("ink segment endpoint ({x:.1},{y:.1}) is outside viewport {vp:?} at {} degrees", expected.degrees()));
            }
        }
        let mut path = Vec::new();
        for k in 1..=4 {
            let f = k as f32 / 4.0;
            let pt = [
                segment[0][0] + (segment[1][0] - segment[0][0]) * f,
                segment[0][1] + (segment[1][1] - segment[0][1]) * f,
            ];
            path.push(window_at(rt, 0, pt)?);
        }
        let (ux, uy) = window_at(rt, 0, segment[1])?;
        let saved_rotation = if bug == Some(BUG_BROKEN_HIT_TEST) {
            let tab = rt.state.tab_mut().unwrap();
            let saved = tab.view.layout.rotation;
            tab.view.layout.rotation = Rotation::Cw0;
            Some(saved)
        } else {
            None
        };
        rt.pointer_move(sx, sy);
        rt.frame(FRAME);
        rt.pointer_down(sx, sy);
        rt.frame(FRAME);
        for (x, y) in path {
            rt.pointer_move(x, y);
            rt.frame(FRAME);
        }
        rt.pointer_up(ux, uy);
        if let Some(saved) = saved_rotation {
            rt.state.tab_mut().unwrap().view.layout.rotation = saved;
        }
        settle(rt);
        let annot = {
            let ed = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).ok_or("Draw tool opened no editor")?;
            let anns = annots::list(&ed.doc, 0).map_err(|e| format!("list annotations: {e}"))?;
            if anns.len() != 1 {
                return Err(format!("ink draw committed {} annotations, expected 1 at {} degrees", anns.len(), expected.degrees()));
            }
            anns.into_iter().find(|a| a.subtype == "Ink").ok_or("committed annotation is not Ink")?
        };
        let markup = annot.markup.clone().ok_or("ink annotation has no markup")?;
        let Shape::Ink(strokes) = markup.shape else {
            return Err("ink annotation shape is not Ink".into());
        };
        let pts: Vec<[f64; 2]> = strokes.iter().flatten().copied().collect();
        if pts.len() < 2 {
            return Err("ink stroke has fewer than two points".into());
        }
        let close = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() <= 1.5 && (a[1] - b[1]).abs() <= 1.5;
        if !close(pts[0], [100.0, 120.0]) || !close(*pts.last().unwrap(), [220.0, 120.0]) {
            return Err(format!(
                "ink canonical stroke points {:?}..{:?}, expected [100,120]..[220,120] at {} degrees",
                pts[0],
                pts.last(),
                expected.degrees()
            ));
        }
        let pad = markup.width / 2.0 + 1.0;
        let want = [100.0 - pad, 120.0 - pad, 220.0 + pad, 120.0 + pad];
        if annot.rect.iter().zip(want).any(|(got, exp)| (*got - exp).abs() > 1.5) {
            return Err(format!(
                "ink canonical rect {:?}, expected canonical {:?} at {} degrees (not rotated/swapped)",
                annot.rect,
                want,
                expected.degrees()
            ));
        }
        if !(annot.rect[2] - annot.rect[0] > 100.0 && annot.rect[3] - annot.rect[1] < 30.0) {
            return Err(format!(
                "ink canonical rect {:?} is not the horizontal canonical segment at {} degrees",
                annot.rect,
                expected.degrees()
            ));
        }
        markup::set_tool(&mut rt.state, Tool::Select);
        settle(rt);
        rt.update(|s, _| edit::undo(s));
        settle(rt);
        if edit::can_undo(&rt.state) || rt.state.tab().is_some_and(|t| t.edit.dirty()) {
            return Err("undoing the accuracy ink edit did not restore a clean tab".into());
        }
        if let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) {
            let left = annots::list(&ed.doc, 0).map_err(|e| format!("list after undo: {e}"))?;
            if !left.is_empty() {
                return Err(format!("undo left {} annotation(s) on page 0", left.len()));
            }
        }
        if let Some(t) = rt.state.tab_mut() {
            t.edit.editor = None;
        }
        rt.invalidate();
        settle(rt);
        tab_clean(rt)?;
    }
    let before = rt.state.view_rotation();
    let now = rotate_toolbar_with_faults(rt, bug)?;
    if now != Rotation::Cw0 || now != before.turn(90) {
        return Err(format!("accuracy rotation did not return to upright: {} degrees", now.degrees()));
    }
    tab_clean(rt)?;
    Ok(())
}

fn tabs_probe(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    ensure_upright_main(rt)?;
    let main_id = rt.state.tabs[0].id;
    set_active_rotation(rt, Rotation::Cw180, bug)?;
    if rt.state.view_rotation() != Rotation::Cw180 {
        return Err("main tab did not reach 180 degrees".into());
    }
    tab_clean(rt)?;
    rt.state.duplicate_tab(main_id);
    settle(rt);
    if rt.state.tabs.len() != 2 {
        return Err(format!("duplicate_tab left {} tabs, expected 2", rt.state.tabs.len()));
    }
    let copy_idx = rt.state.active;
    if copy_idx == 0 {
        return Err("duplicate_tab did not activate the new tab".into());
    }
    wait_tab_doc(rt, copy_idx)?;
    rt.state.fit(Fit::Page);
    settle(rt);
    set_active_rotation(rt, Rotation::Cw90, bug)?;
    if rt.state.tabs[copy_idx].view.rotation() != Rotation::Cw90 {
        return Err(format!("copy tab is at {} degrees, expected 90", rt.state.tabs[copy_idx].view.rotation().degrees()));
    }
    if rt.state.tabs[0].view.rotation() != Rotation::Cw180 {
        return Err(format!(
            "rotating the copy tab changed the main tab to {} degrees",
            rt.state.tabs[0].view.rotation().degrees()
        ));
    }
    tab_clean(rt)?;

    rt.state.activate(0);
    settle(rt);
    if rt.state.view_rotation() != Rotation::Cw180 {
        return Err(format!("main tab lost its 180 degree rotation after switch: {}", rt.state.view_rotation().degrees()));
    }
    let main_rect = page0_rect(rt)?;
    if !(main_rect[2] < main_rect[3]) {
        return Err(format!("main tab at 180 degrees should stay portrait, rect={main_rect:?}"));
    }
    if a11y_pressed(rt, "rotate-view") != Some(true) {
        return Err("main tab at 180 degrees shows rotate-view unpressed".into());
    }
    if rt.state.tabs[copy_idx].view.rotation() != Rotation::Cw90 {
        return Err("copy tab lost its 90 degree rotation while main is shown".into());
    }

    rt.state.activate(copy_idx);
    settle(rt);
    if rt.state.view_rotation() != Rotation::Cw90 {
        return Err(format!("copy tab lost its 90 degree rotation after switch back: {}", rt.state.view_rotation().degrees()));
    }
    let copy_rect = page0_rect(rt)?;
    if !(copy_rect[2] > copy_rect[3]) {
        return Err(format!("copy tab at 90 degrees should be landscape, rect={copy_rect:?}"));
    }
    if a11y_pressed(rt, "rotate-view") != Some(true) {
        return Err("copy tab at 90 degrees shows rotate-view unpressed".into());
    }
    if rt.state.tabs[0].view.rotation() != Rotation::Cw180 {
        return Err("main tab rotation changed while copy tab is shown".into());
    }

    let tabs_before = rt.state.tabs.len();
    rt.state.close_tab(copy_idx);
    settle(rt);
    if rt.state.tabs.len() != tabs_before - 1 {
        return Err(format!("closing the rotated copy left {} tabs", rt.state.tabs.len()));
    }
    if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
        return Err("closing the rotated copy opened the unsaved-changes dialog".into());
    }
    if rt.state.active != 0 || rt.state.view_rotation() != Rotation::Cw180 {
        return Err(format!(
            "after closing the copy, active={} rotation={} degrees",
            rt.state.active,
            rt.state.view_rotation().degrees()
        ));
    }
    let before = rt.state.view_rotation();
    run_command(rt, "reset-view-rotation")?;
    let now = rt.state.view_rotation();
    if !now.is_zero() {
        return Err("reset-view-rotation did not reset main after closing copy".into());
    }
    internal_rotation_faults(rt, before, now, bug)?;
    tab_clean(rt)?;
    Ok(())
}

fn perform(rt: &mut Rt, action: Action, m: &Model, bug: Option<&str>, dir: &Path) -> Result<(), String> {
    match action {
        Action::ClickRotate => click(rt, "rotate-view")?,
        Action::MenuRight => {
            open_rotate_menu(rt)?;
            if rt.find("own-menu-reset").is_some() != !rt.state.view_rotation().is_zero() {
                return Err("rotation menu Reset row visibility does not match rotation".into());
            }
            click(rt, "own-menu-right")?;
            if rt.state.own_menu.is_some() {
                return Err("rotation menu stayed open after Right".into());
            }
        }
        Action::MenuLeft => {
            open_rotate_menu(rt)?;
            if rt.find("own-menu-reset").is_some() != !rt.state.view_rotation().is_zero() {
                return Err("rotation menu Reset row visibility does not match rotation".into());
            }
            click(rt, "own-menu-left")?;
            if rt.state.own_menu.is_some() {
                return Err("rotation menu stayed open after Left".into());
            }
        }
        Action::MenuReset => {
            open_rotate_menu(rt)?;
            if rt.find("own-menu-reset").is_none() {
                return Err("rotation menu has no Reset while turned".into());
            }
            click(rt, "own-menu-reset")?;
            if rt.state.own_menu.is_some() {
                return Err("rotation menu stayed open after Reset".into());
            }
        }
        Action::CmdRight => run_command(rt, "rotate-view-right")?,
        Action::CmdLeft => run_command(rt, "rotate-view-left")?,
        Action::CmdReset => run_command(rt, "reset-view-rotation")?,
        Action::FitWidth => {
            rt.state.fit(Fit::Width);
            settle(rt);
        }
        Action::FitPage => {
            rt.state.fit(Fit::Page);
            settle(rt);
        }
        Action::ZoomIn => {
            rt.state.zoom_step(true);
            settle(rt);
        }
        Action::ZoomOut => {
            rt.state.zoom_step(false);
            settle(rt);
        }
        Action::MenuProbe => menu_probe(rt, bug)?,
        Action::CommandsProbe => commands_probe(rt, bug)?,
        Action::SidebarProbe => sidebar_probe(rt, bug)?,
        Action::CloseProbe => {
            close_probe(rt, bug)?;
            close_probe_reopen(rt, dir)?;
        }
        Action::SignedProbe => signed_probe(rt, dir, bug)?,
        Action::AccuracyProbe => accuracy_probe(rt, bug)?,
        Action::TabsProbe => tabs_probe(rt, bug)?,
    }
    let _ = m;
    Ok(())
}

fn check(rt: &Rt, m: &Model, dir: &Path, label: &str) -> Result<(), String> {
    let expected = Rotation::from_quarter_turns(m.rotation);
    let actual = rt.state.view_rotation();
    if actual != expected {
        return Err(format!("view-rotate/rotation: rotation is {} degrees, expected {}", actual.degrees(), expected.degrees()));
    }
    if rt.state.tabs.len() != 1 {
        return Err(format!("view-rotate/tabs: expected one tab, have {}", rt.state.tabs.len()));
    }
    let tab = rt.state.tab().ok_or("view-rotate/tab: no active tab")?;
    if tab.doc.is_none() || !tab.path.ends_with(MAIN) {
        return Err("view-rotate/tab: active tab is not the main fixture".into());
    }
    check_disk(dir)?;
    if tab.edit.dirty() {
        return Err(format!("view-rotate/dirty: rotating the view dirties the tab at {} degrees", expected.degrees()));
    }
    if edit::has_editor(&rt.state, rt.state.active) {
        return Err(format!("view-rotate/editor: view operation created an editor at {} degrees", expected.degrees()));
    }
    if edit::can_undo(&rt.state) {
        return Err(format!("view-rotate/undo: view operation added an undo step at {} degrees", expected.degrees()));
    }
    if rt.state.edit.closing.is_some() || rt.find("closing-dialog").is_some() {
        return Err("view-rotate/closing: the unsaved-changes closing dialog is open".into());
    }
    if rt.find("signed-save-dialog").is_some() {
        return Err("view-rotate/signed-save: the signed-copy dialog is open".into());
    }
    if rt.state.own_menu.is_some() {
        return Err("view-rotate/menu: a menu stayed open".into());
    }
    let (_rect, help) = rotate_button(rt)?;
    let pressed = a11y_pressed(rt, "rotate-view").ok_or("view-rotate/highlight: rotate-view is missing from the accessibility tree")?;
    let want_pressed = !expected.is_zero();
    if pressed != want_pressed {
        return Err(format!(
            "view-rotate/highlight: rotate-view pressed={pressed}, expected {want_pressed} at {} degrees",
            expected.degrees()
        ));
    }
    let help = help.unwrap_or_default();
    if want_pressed {
        let degree = format!("{}°", expected.degrees());
        if !help.contains(&degree) {
            return Err(format!(
                "view-rotate/tooltip: rotate-view help {help:?} does not show {degree} at {} degrees",
                expected.degrees()
            ));
        }
    } else if help.contains('°') {
        return Err(format!("view-rotate/tooltip: upright rotate-view help {help:?} still shows an angle"));
    }
    let page = page0_rect(rt)?;
    let raw = *tab.view.layout.sizes.get(0).ok_or("view-rotate/page: page 0 size missing")?;
    let display = expected.size(raw);
    let want_landscape = display.w > display.h;
    if (page[2] > page[3]) != want_landscape {
        return Err(format!(
            "view-rotate/orientation: page-0 rect {page:?} is {} at {} degrees, expected {}",
            if page[2] > page[3] { "landscape" } else { "portrait" },
            expected.degrees(),
            if want_landscape { "landscape" } else { "portrait" }
        ));
    }
    let got_ratio = page[2] / page[3];
    let want_ratio = display.w / display.h;
    if (got_ratio - want_ratio).abs() > 0.02 * want_ratio {
        return Err(format!(
            "view-rotate/orientation: page-0 ratio {got_ratio:.3} is not {want_ratio:.3} at {} degrees",
            expected.degrees()
        ));
    }
    let reset = commands::by_id("reset-view-rotation").ok_or("view-rotate/reset: missing reset-view-rotation")?;
    if reset.is_enabled(&rt.state) != !expected.is_zero() {
        return Err(format!(
            "view-rotate/reset: reset-view-rotation enabled={} at {} degrees",
            reset.is_enabled(&rt.state),
            expected.degrees()
        ));
    }
    crate::ui_geometry::require_clean(rt, &format!("view-rotate/{label}/{}", expected.degrees()))?;
    Ok(())
}

impl Host for ViewRotateHost {
    type App = Desktop;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        std::fs::write(dir.join(MAIN), main_pdf()).map_err(|e| Failure::assert(HOST, format!("write {MAIN}: {e}")))?;
        std::fs::write(dir.join(SIGNED), signed_pdf()).map_err(|e| Failure::assert(HOST, format!("write {SIGNED}: {e}")))?;
        let path = dir.join(MAIN);
        let desktop = Desktop::start(dir)?;
        desktop
            .run(move |rt| {
                rt.set_system_reduced_motion(true);
                rt.state.reduced_motion.set(true);
                rt.state.open_path(path);
                wait_tab_doc(rt, 0)?;
                rt.state.fit(Fit::Page);
                settle(rt);
                Ok(super::snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(desktop)
    }

    fn act(&self, app: &mut Desktop, (action, m): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let dir = app.dir.clone();
        let label = action.label();
        app.run(move |rt| {
            let before = rt.state.view_rotation();
            perform(rt, action, &m, bug.as_deref(), &dir)?;
            let now = rt.state.view_rotation();
            outer_rotation_faults(rt, before, now, bug.as_deref())?;
            check(rt, &m, &dir, label)?;
            Ok(super::snap(rt))
        })
        .map_err(|e| Failure::assert(format!("{HOST}/{label}"), e))?;
        Ok(())
    }
}

impl Test for ViewRotate {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Non-destructive desktop view rotation: toolbar button, menu and View commands; pressed highlight and angle help; page orientation; clean close; stored-orientation sidebar thumbnails; signed PDF; search, selection and ink in rotated quadrants; independent tab rotations; distinct View/Edit rotation keys".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ViewRotateHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m = &*w.state;
        if m.stage < 4 {
            return vec![Choice::exact(ClickRotate)];
        }
        let forced = match m.stage {
            4 => Some(AccuracyProbe),
            5 => Some(TabsProbe),
            6 => Some(SignedProbe),
            7 => Some(MenuProbe),
            8 => Some(CommandsProbe),
            9 => Some(SidebarProbe),
            10 => Some(CloseProbe),
            _ => None,
        };
        if let Some(a) = forced {
            return vec![Choice::exact(a)];
        }
        let mut out = vec![
            Choice::exact(ClickRotate).weight(4),
            Choice::exact(MenuRight).weight(2),
            Choice::exact(MenuLeft).weight(2),
            Choice::exact(CmdRight).weight(2),
            Choice::exact(CmdLeft).weight(2),
            Choice::exact(FitWidth).weight(2),
            Choice::exact(FitPage).weight(2),
            Choice::exact(ZoomIn).weight(1),
            Choice::exact(ZoomOut).weight(1),
        ];
        if m.rotation != 0 {
            out.push(Choice::exact(MenuReset).weight(2));
            out.push(Choice::exact(CmdReset).weight(2));
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        m.stage = m.stage.saturating_add(1);
        match action {
            Action::ClickRotate | Action::MenuRight | Action::CmdRight => {
                m.rotation = (m.rotation + 1) % 4;
            }
            Action::MenuLeft | Action::CmdLeft => {
                m.rotation = (m.rotation + 3) % 4;
            }
            Action::MenuReset | Action::CmdReset => {
                m.rotation = 0;
            }
            Action::FitWidth | Action::FitPage | Action::ZoomIn | Action::ZoomOut => {}
            Action::MenuProbe | Action::CommandsProbe | Action::SidebarProbe | Action::CloseProbe | Action::SignedProbe | Action::AccuracyProbe | Action::TabsProbe => {
                m.rotation = 0;
            }
        }
        let after = w.state.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
