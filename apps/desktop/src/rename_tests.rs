#![cfg(all(test, feature = "fs"))]

//! Headless integration tests for renaming an open file from the tab strip and dialog.

use crate::app::App;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::Op;
use rune::{A11yIssue, El};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("reader-rename-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.join(name);
        std::fs::write(&path, bytes).expect("write fixture");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn page_objects(page_count: usize) -> Vec<String> {
    let font_id = 3 + 2 * page_count;
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
            (0..page_count).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ")
        ),
    ];
    for i in 0..page_count {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {} 0 R >>",
            3 + page_count + i
        ));
    }
    for i in 0..page_count {
        let body = format!("BT /F1 24 Tf 72 700 Td (Page {}) Tj ET", i + 1);
        objs.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string());
    objs
}

fn pdf_bytes(page_count: usize) -> Vec<u8> {
    build_pdf(&page_objects(page_count))
}

fn large_pdf(pad_len: usize) -> Vec<u8> {
    let mut objs = page_objects(1);
    objs.push(format!(
        "<< /Length {pad_len} >>\nstream\n{}\nendstream",
        "A".repeat(pad_len)
    ));
    build_pdf(&objs)
}

fn runtime() -> rune::Runtime<App> {
    crate::init_headless_process();
    let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(false, 1.0));
    rt.update(|s, _| {
        s.tabs.clear();
        s.active = 0;
        s.recent.clear();
        s.recents = Default::default();
        s.reading_docs.clear();
        s.folds.clear();
        s.dirs = None;
        s.bench = true;
    });
    settle(&mut rt);
    rt
}

fn settle(rt: &mut rune::Runtime<App>) {
    rt.invalidate();
    for _ in 0..4 {
        rt.frame(FRAME);
        rt.settle_all();
    }
    rt.frame(FRAME);
}

fn assert_audit_clean(label: &str, rt: &rune::Runtime<App>) {
    let issues: Vec<A11yIssue> = rt.a11y_audit();
    let detail = issues
        .iter()
        .map(|i| {
            let loc = i.location.as_ref().map(|l| l.to_string()).unwrap_or_default();
            format!("{} on {:?} ({}): {} [{loc}]", i.rule, i.key, i.role, i.detail)
        })
        .collect::<Vec<_>>()
        .join("\n  ");
    assert!(issues.is_empty(), "{label}: a11y_audit defects:\n  {detail}");
}

fn open_paths(rt: &mut rune::Runtime<App>, paths: &[PathBuf]) {
    let paths = paths.to_vec();
    rt.update(move |s, _| {
        s.tabs.clear();
        s.active = 0;
        for path in paths {
            s.open_path(path);
        }
    });
    for _ in 0..60 {
        if !rt.state.tabs.is_empty() && rt.state.tabs.iter().all(|t| t.doc.is_some()) {
            break;
        }
        rt.frame(FRAME);
    }
    assert!(!rt.state.tabs.is_empty(), "expected opened tabs");
    assert!(rt.state.tabs.iter().all(|t| t.doc.is_some()), "all opened documents loaded");
    settle(rt);
}

fn center_of(rt: &rune::Runtime<App>, key: &str) -> (f32, f32) {
    let rect = rt.presented(key).unwrap_or_else(|| panic!("element {key} not presented")).0;
    (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5)
}

fn click_at(rt: &mut rune::Runtime<App>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn click_key(rt: &mut rune::Runtime<App>, key: &str) {
    let (x, y) = center_of(rt, key);
    click_at(rt, x, y);
}

fn press_key(rt: &mut rune::Runtime<App>, key: rune::Key) {
    rt.key(rune::KeyEvent { key, mods: rune::Mods::default() });
    settle(rt);
}

fn type_text(rt: &mut rune::Runtime<App>, text: &str) {
    press_key(rt, rune::Key::Text(text.into()));
}

fn open_rename_via_title(rt: &mut rune::Runtime<App>, id: u64) {
    assert!(rt.state.rename.is_none(), "rename dialog should start closed");
    click_key(rt, &format!("tab-title-{id}"));
    assert!(rt.state.rename.is_some(), "clicking active tab title should open Rename");
}

fn tab_ids(rt: &rune::Runtime<App>) -> Vec<u64> {
    rt.state.tabs.iter().map(|t| t.id).collect()
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read temp dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn inactive_tab_click_switches_and_active_tab_click_opens_rename_with_stem_selected() {
    let tmp = TempDir::new("click");
    let download = tmp.write("download.pdf", &pdf_bytes(2));
    let report = tmp.write("report.2026.pdf", &pdf_bytes(1));
    let mut rt = runtime();
    open_paths(&mut rt, &[download, report]);
    let ids = tab_ids(&rt);
    assert_eq!(ids.len(), 2);
    assert_eq!(rt.state.active, 1, "last opened tab is active");

    // Inactive click switches only.
    let (x, y) = center_of(&rt, &format!("t-{}", ids[0]));
    click_at(&mut rt, x, y);
    assert_eq!(rt.state.active, 0, "clicking inactive tab must switch to it");
    assert!(rt.state.rename.is_none(), "switching tabs must not open Rename");

    // Active filename click opens Rename with the stem selected.
    open_rename_via_title(&mut rt, ids[0]);
    {
        let st = rt.state.rename.as_ref().expect("rename state");
        assert_eq!(st.tab_id, ids[0]);
        assert_eq!(st.name.text, "download.pdf");
        assert_eq!(st.name.selected(), "download");
        assert_eq!(st.name.range(), (0, 8));
    }
    press_key(&mut rt, rune::Key::Escape);
    assert!(rt.state.rename.is_none());

    // Multi-dot filename preselection.
    let (x, y) = center_of(&rt, &format!("t-{}", ids[1]));
    click_at(&mut rt, x, y);
    assert_eq!(rt.state.active, 1);
    assert!(rt.state.rename.is_none());
    open_rename_via_title(&mut rt, ids[1]);
    {
        let st = rt.state.rename.as_ref().expect("rename state");
        assert_eq!(st.tab_id, ids[1]);
        assert_eq!(st.name.text, "report.2026.pdf");
        assert_eq!(st.name.selected(), "report.2026");
        assert_eq!(st.name.range(), (0, 11));
    }
    press_key(&mut rt, rune::Key::Escape);
    assert!(rt.state.rename.is_none());

    // Right-click on the active filename opens the tab menu with Rename; picking it opens dialog.
    let active_id = ids[1];
    let (x, y) = center_of(&rt, &format!("tab-title-{active_id}"));
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    assert!(rt.state.rename.is_none(), "right-click must not open Rename directly");
    let menu = rt.state.own_menu.as_ref().expect("tab context menu opened");
    assert!(menu.has_item("rename"), "tab menu should contain rename: {:?}", menu.item_ids());
    rt.try_click("own-menu-rename").expect("pick Rename from tab menu");
    settle(&mut rt);
    assert!(rt.state.rename.is_some(), "picking Rename should open dialog");
    assert_eq!(rt.state.rename.as_ref().unwrap().tab_id, active_id);
    press_key(&mut rt, rune::Key::Escape);
    assert!(rt.state.rename.is_none());

    // Vertical tab mode: clicking inactive switches only; active title opens Rename.
    rt.update(|s, _| {
        s.tab_layout.vertical = true;
        s.tab_layout.pinned = true;
    });
    settle(&mut rt);
    assert!(rt.presented("tab-rail").is_some(), "vertical rail should mount");
    let (x, y) = center_of(&rt, &format!("t-{}", ids[0]));
    click_at(&mut rt, x, y);
    assert_eq!(rt.state.active, 0, "inactive vertical tab click switches");
    assert!(rt.state.rename.is_none(), "inactive vertical tab click must not open Rename");
    open_rename_via_title(&mut rt, ids[0]);
    {
        let st = rt.state.rename.as_ref().expect("rename state");
        assert_eq!(st.tab_id, ids[0]);
        assert_eq!(st.name.text, "download.pdf");
        assert_eq!(st.name.selected(), "download");
    }
    press_key(&mut rt, rune::Key::Escape);
    assert!(rt.state.rename.is_none());
    let (x, y) = center_of(&rt, &format!("t-{}", ids[1]));
    click_at(&mut rt, x, y);
    assert_eq_active(&rt, 1);
    assert!(rt.state.rename.is_none());
    open_rename_via_title(&mut rt, ids[1]);
    assert_eq!(rt.state.rename.as_ref().unwrap().name.selected(), "report.2026");
    press_key(&mut rt, rune::Key::Escape);

    // Back to horizontal: active tab close button closes without opening Rename.
    rt.update(|s, _| {
        s.tab_layout.vertical = false;
        s.tab_layout.pinned = false;
    });
    settle(&mut rt);
    let active_id = rt.state.tabs[rt.state.active].id;
    let (tx, ty) = center_of(&rt, &format!("t-{active_id}"));
    rt.pointer_move(tx, ty);
    rt.frame(FRAME);
    let (cx, cy) = center_of(&rt, &format!("tab-close-{active_id}"));
    click_at(&mut rt, cx, cy);
    assert_eq!(rt.state.tabs.len(), 1, "clicking close button must close the active tab");
    assert!(rt.state.tabs.iter().all(|t| t.id != active_id), "closed tab must be gone");
    assert!(rt.state.rename.is_none(), "closing a tab must not open Rename");
}

fn assert_eq_active(rt: &rune::Runtime<App>, expected: usize) {
    assert_eq!(rt.state.active, expected);
}

#[test]
fn dragging_active_tab_does_not_open_rename() {
    let tmp = TempDir::new("drag");
    let files = [
        tmp.write("one.pdf", &pdf_bytes(1)),
        tmp.write("two.pdf", &pdf_bytes(1)),
        tmp.write("three.pdf", &pdf_bytes(1)),
    ];
    let mut rt = runtime();
    open_paths(&mut rt, &files);
    let before = tab_ids(&rt);
    assert_eq!(before.len(), 3);
    let active_id = rt.state.tabs[rt.state.active].id;
    assert_eq_active(&rt, 2);

    // Vertical drag down and back: no Rename dialog.
    let (fx, fy) = center_of(&rt, &format!("tab-title-{active_id}"));
    rt.pointer_move(fx, fy);
    rt.pointer_down(fx, fy);
    rt.frame(FRAME);
    for step in 1..=6 {
        let y = fy + 30.0 * (step as f32 / 6.0);
        rt.pointer_move(fx, y);
        rt.frame(FRAME);
    }
    for step in 1..=6 {
        let y = fy + 30.0 * (1.0 - step as f32 / 6.0);
        rt.pointer_move(fx, y);
        rt.frame(FRAME);
    }
    rt.pointer_up(fx, fy);
    settle(&mut rt);
    assert!(rt.state.rename.is_none(), "vertical drag on active title must not open Rename");
    assert_eq!(tab_ids(&rt), before, "vertical drag back must keep tab order");

    // Horizontal drag starting directly on the active title reorders and does not open Rename.
    let active_id = rt.state.tabs[rt.state.active].id;
    let (fx, fy) = center_of(&rt, &format!("tab-title-{active_id}"));
    let target_id = before[1];
    let target = rt.presented(&format!("t-{target_id}")).expect("target tab rect").0;
    let tx = target[0] + target[2] * 0.2;
    rt.pointer_move(fx, fy);
    rt.pointer_down(fx, fy);
    rt.frame(FRAME);
    for step in 1..=8 {
        let x = fx + (tx - fx) * (step as f32 / 8.0);
        rt.pointer_move(x, fy);
        rt.frame(FRAME);
    }
    rt.pointer_up(tx, fy);
    settle(&mut rt);
    assert!(rt.state.rename.is_none(), "horizontal drag on active title must not open Rename");
    let after = tab_ids(&rt);
    assert_ne!(after, before, "horizontal drag should reorder tabs");
    let mut sorted_before = before.clone();
    let mut sorted_after = after.clone();
    sorted_before.sort_unstable();
    sorted_after.sort_unstable();
    assert_eq!(sorted_before, sorted_after, "reorder keeps the same tabs");
    assert!(after.contains(&active_id));
}

#[test]
fn escape_and_cancel_leave_file_and_tab_unchanged() {
    let tmp = TempDir::new("cancel");
    let bytes = pdf_bytes(1);
    let download = tmp.write("download.pdf", &bytes);
    let mut rt = runtime();
    open_paths(&mut rt, std::slice::from_ref(&download));
    let id = rt.state.tabs[0].id;
    let orig_path = rt.state.tabs[0].path.clone();
    assert_eq!(rt.state.tabs[0].title, "download.pdf");

    // Escape after typing.
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "changed");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "changed.pdf");
    press_key(&mut rt, rune::Key::Escape);
    assert!(rt.state.rename.is_none(), "Escape must close the dialog");
    assert!(download.exists(), "original file must remain");
    assert!(!tmp.join("changed.pdf").exists(), "typed target must not be created");
    assert_eq!(rt.state.tabs[0].title, "download.pdf");
    assert_eq!(rt.state.tabs[0].path, orig_path);
    assert_eq!(std::fs::read(&download).unwrap(), bytes);

    // Cancel button after typing.
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "changed2");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "changed2.pdf");
    click_key(&mut rt, "rename-file-cancel");
    assert!(rt.state.rename.is_none(), "Cancel must close the dialog");
    assert!(download.exists());
    assert!(!tmp.join("changed2.pdf").exists());
    assert_eq!(rt.state.tabs[0].title, "download.pdf");
    assert_eq!(rt.state.tabs[0].path, orig_path);
    assert_eq!(std::fs::read(&download).unwrap(), bytes);

    // Enter without modifying the name closes without touching disk or erroring.
    open_rename_via_title(&mut rt, id);
    press_key(&mut rt, rune::Key::Enter);
    assert!(rt.state.rename.is_none(), "unchanged Enter must close the dialog");
    assert!(rt.state.edit.error.is_none(), "unchanged Enter must not show an error");
    assert!(download.exists(), "original file must remain");
    assert_eq!(std::fs::read(&download).unwrap(), bytes);
    assert_eq!(rt.state.tabs[0].title, "download.pdf");
    assert_eq!(rt.state.tabs[0].path, orig_path);
}

#[test]
fn invalid_names_and_collision_show_inline_error_and_keep_files_intact() {
    let tmp = TempDir::new("invalid");
    let a_bytes = pdf_bytes(2);
    let existing_bytes = pdf_bytes(1);
    let a = tmp.write("a.pdf", &a_bytes);
    let existing = tmp.write("existing.pdf", &existing_bytes);
    let mut rt = runtime();
    open_paths(&mut rt, std::slice::from_ref(&a));
    let id = rt.state.tabs[0].id;
    let baseline_names = dir_names(tmp.path());
    assert_eq!(baseline_names, vec!["a.pdf".to_string(), "existing.pdf".to_string()]);

    let check_intact = |rt: &rune::Runtime<App>, label: &str| {
        assert!(rt.state.rename.is_some(), "{label}: dialog must stay open");
        assert!(rt.find("rename-file-error").is_some(), "{label}: inline error must render");
        assert_eq!(std::fs::read(&a).unwrap(), a_bytes, "{label}: a.pdf bytes unchanged");
        assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes, "{label}: existing.pdf bytes unchanged");
        assert_eq!(dir_names(tmp.path()), baseline_names, "{label}: no files created or removed");
    };

    // Empty name: Backspace deletes preselected stem, leaving ".pdf".
    open_rename_via_title(&mut rt, id);
    press_key(&mut rt, rune::Key::Backspace);
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, ".pdf");
    press_key(&mut rt, rune::Key::Enter);
    check_intact(&rt, "empty name");
    press_key(&mut rt, rune::Key::Escape);

    // Path separator.
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "foo/bar");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "foo/bar.pdf");
    press_key(&mut rt, rune::Key::Enter);
    check_intact(&rt, "path separator");
    press_key(&mut rt, rune::Key::Escape);

    // ".." (replacing preselected stem -> "...pdf", and replacing full field -> "..").
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "..");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "...pdf");
    press_key(&mut rt, rune::Key::Enter);
    check_intact(&rt, "dot dot stem");
    rt.update(|s, _| {
        let st = s.rename.as_mut().unwrap();
        let len = st.name.text.len();
        st.name.set_selection(0, len);
    });
    type_text(&mut rt, "..");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "..");
    press_key(&mut rt, rune::Key::Enter);
    check_intact(&rt, "dot dot");
    press_key(&mut rt, rune::Key::Escape);

    // Windows reserved device name.
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "CON");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "CON.pdf");
    click_key(&mut rt, "rename-file-apply");
    check_intact(&rt, "reserved name");
    press_key(&mut rt, rune::Key::Escape);

    // Collision with an existing file.
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "existing");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "existing.pdf");
    press_key(&mut rt, rune::Key::Enter);
    check_intact(&rt, "collision");
    assert!(rt.state.rename.as_ref().unwrap().error.is_some(), "collision sets submit error");
    press_key(&mut rt, rune::Key::Escape);
}

#[test]
fn successful_rename_updates_disk_state_preserves_view_and_dirty_edits_and_saves_to_new_path() {
    let tmp = TempDir::new("success");
    let original_bytes = pdf_bytes(2);
    let download = tmp.write("download.pdf", &original_bytes);
    let other = tmp.write("other.pdf", &pdf_bytes(1));
    let mut rt = runtime();
    open_paths(&mut rt, &[download.clone(), other.clone()]);
    assert_eq!(rt.state.tabs.len(), 2);
    rt.update(|s, _| s.activate(0));
    settle(&mut rt);
    let id = rt.state.tabs[0].id;
    let old_path = rt.state.tabs[0].path.clone();
    let other_path = rt.state.tabs[1].path.clone();
    assert_eq!(old_path.file_name().unwrap().to_string_lossy(), "download.pdf");
    assert_eq!(other_path.file_name().unwrap().to_string_lossy(), "other.pdf");
    assert_eq!(rt.state.active, 0);

    // Seed session-like state keyed by the canonical path.
    let seed_path = old_path.clone();
    rt.update(move |s, _| {
        s.recent = vec![seed_path.clone()];
        s.recents.meta.clear();
        s.recents.meta.insert(seed_path.clone(), crate::recents::Meta { pages: Some(2), thumb: None });
        s.reading_docs = vec![seed_path.clone()];
        s.folds = vec![crate::session::Folds { path: seed_path.clone(), rows: 2, changed: vec![0] }];
        crate::edit::document::remember_password(&seed_path, "secret-sesame".to_string());
    });
    assert!(crate::edit::document::password(&old_path).is_some());

    // Page 2, non-default zoom and scroll.
    rt.update(|s, _| {
        s.go_to_page(1, Some(120.0));
        s.set_zoom(1.5, None);
    });
    settle(&mut rt);
    assert_eq!(rt.state.tab().unwrap().view.current_page(rt.state.viewport), 1);
    assert_eq!(rt.state.tab().unwrap().view.fit, crate::tab::Fit::None);
    assert!(rt.state.tab().unwrap().view.scroll[1] > 0.0);

    // Unsaved edit: rotate page 0.
    rt.update(|s, _| {
        assert!(crate::edit::apply(s, Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).is_some());
    });
    settle(&mut rt);
    assert!(rt.state.tabs[0].edit.dirty(), "rotation should make the tab dirty");

    let view_before = {
        let s = &rt.state;
        let t = &s.tabs[0];
        (
            t.view.current_page(s.viewport),
            t.view.vis.current,
            t.view.scroll,
            t.view.zoom(),
            t.view.fit,
        )
    };
    assert_eq!(view_before.0, 1, "still on page 2 before rename");
    assert_eq!(view_before.1, 1, "visible page index is 2");
    assert_eq!(view_before.4, crate::tab::Fit::None);
    assert!((view_before.3 - 1.5).abs() < 1e-3);
    assert!(view_before.2[1] > 0.0, "scroll offset is non-default");
    let other_before = {
        let s = &rt.state;
        let t = &s.tabs[1];
        (
            t.id,
            t.title.clone(),
            t.path.clone(),
            t.view.scroll,
            t.view.zoom(),
            t.view.fit,
            t.view.vis.current,
            t.edit.dirty(),
            t.doc.as_ref().map(|d| d.id()),
        )
    };
    let disk_bytes = std::fs::read(&old_path).unwrap();
    assert_eq!(disk_bytes, original_bytes);

    // Rename via clicking the active tab title, replacing the preselected stem and keeping .pdf.
    open_rename_via_title(&mut rt, id);
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "download.pdf");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.selected(), "download");
    type_text(&mut rt, "invoice");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "invoice.pdf");
    let _ = rt.take_announcements();
    press_key(&mut rt, rune::Key::Enter);
    let anns = rt.take_announcements();

    let expected = tmp.join("invoice.pdf");
    let expected_canon = std::fs::canonicalize(&expected).expect("renamed invoice.pdf exists");
    assert!(rt.state.rename.is_none(), "dialog closed after rename");
    assert!(!old_path.exists(), "old path must be gone");
    assert!(expected.exists(), "renamed file must exist");
    assert_eq!(std::fs::read(&expected).unwrap(), original_bytes, "unsaved edit must not be written to disk");
    assert!(
        anns.iter().any(|(text, region)| text.contains("invoice.pdf") && *region == rune::LiveRegion::Polite),
        "polite announcement should mention invoice.pdf: {anns:?}"
    );

    {
        let s = &rt.state;
        assert_eq!(s.tabs.len(), 2, "rename must not add or remove tabs");
        let t = &s.tabs[0];
        assert_eq!(t.id, id);
        assert_eq!(t.title, "invoice.pdf");
        assert_eq!(t.path, expected_canon);
        assert!(t.edit.dirty(), "unsaved edit stays dirty after rename");
        let view_after = (
            t.view.current_page(s.viewport),
            t.view.vis.current,
            t.view.scroll,
            t.view.zoom(),
            t.view.fit,
        );
        assert_eq!(view_after, view_before, "page, scroll, zoom and fit preserved");
        assert!(t.inbox.is_some(), "watcher should re-follow the renamed file");
        assert!(s.recovery.changed.is_none(), "rename must not cause a spurious external-change prompt");
        assert!(s.recent.contains(&expected_canon), "recents points at the renamed path");
        assert!(!s.recent.contains(&old_path), "recents no longer lists the old path");
        let meta = s.recents.meta.get(&expected_canon).expect("recents meta moved");
        assert_eq!(meta.pages, Some(2));
        assert!(!s.recents.meta.contains_key(&old_path));
        assert!(s.reading_docs.contains(&expected_canon));
        assert!(!s.reading_docs.contains(&old_path));
        assert!(s.folds.iter().any(|f| f.path == expected_canon && f.rows == 2 && f.changed == vec![0]));
        assert!(!s.folds.iter().any(|f| f.path == old_path));
        assert_eq!(crate::edit::document::password(&expected_canon).as_deref(), Some("secret-sesame"));
        assert!(crate::edit::document::password(&old_path).is_none());

        let o = &s.tabs[1];
        let other_after = (
            o.id,
            o.title.clone(),
            o.path.clone(),
            o.view.scroll,
            o.view.zoom(),
            o.view.fit,
            o.view.vis.current,
            o.edit.dirty(),
            o.doc.as_ref().map(|d| d.id()),
        );
        assert_eq!(other_after, other_before, "the other tab must be untouched");
    }

    // Opening the renamed path deduplicates to the same tab.
    let reopen = expected_canon.clone();
    rt.update(move |s, _| s.open_path(reopen.clone()));
    settle(&mut rt);
    assert_eq!(rt.state.tabs.len(), 2, "reopening renamed path must deduplicate");
    assert_eq!(rt.state.active, 0, "duplicate open keeps the renamed tab active");
    assert_eq!(rt.state.tabs[0].id, id);
    assert_eq!(rt.state.tabs[0].path, expected_canon);

    // Subsequent Save writes the rotated page to the renamed path.
    assert!(crate::edit::save(&mut rt.state, 0, None), "save after rename should succeed");
    assert_eq!(rt.state.tabs.len(), 2);
    assert!(!rt.state.tabs[0].edit.dirty(), "save clears dirty state");
    assert!(expected.exists());
    assert!(!old_path.exists(), "save must not recreate the old path");
    let saved = Document::open(&expected_canon).expect("reopen saved invoice.pdf");
    assert_eq!(saved.page_count(), 2);
    let size0 = saved.page_size(0).expect("page 0 size");
    assert!(size0.w > size0.h, "rotated page 0 should be landscape: {size0:?}");

    // Omitting .pdf appends the original extension, applied via clicking Apply.
    open_rename_via_title(&mut rt, id);
    rt.update(|s, _| {
        let st = s.rename.as_mut().expect("rename state");
        let len = st.name.text.len();
        st.name.set_selection(0, len);
    });
    type_text(&mut rt, "final-report");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "final-report");
    click_key(&mut rt, "rename-file-apply");
    assert!(rt.state.rename.is_none(), "apply closes the dialog");
    let final_path = tmp.join("final-report.pdf");
    assert!(final_path.exists(), "missing extension should be recovered as .pdf");
    assert!(!expected.exists(), "previous path must be gone after rename");
    assert_eq!(rt.state.tabs[0].title, "final-report.pdf");
    assert_eq!(rt.state.tabs[0].path, std::fs::canonicalize(&final_path).unwrap());
}

#[test]
fn case_only_rename_succeeds() {
    let tmp = TempDir::new("case");
    let bytes = pdf_bytes(1);
    let foo = tmp.write("foo.pdf", &bytes);
    let mut rt = runtime();
    open_paths(&mut rt, &[foo]);
    let id = rt.state.tabs[0].id;
    open_rename_via_title(&mut rt, id);
    type_text(&mut rt, "Foo");
    assert_eq!(rt.state.rename.as_ref().unwrap().name.text, "Foo.pdf");
    press_key(&mut rt, rune::Key::Enter);
    assert!(rt.state.rename.is_none(), "case-only rename closes dialog");

    let names = dir_names(tmp.path());
    assert!(names.iter().any(|n| n == "Foo.pdf"), "exact casing must be listed: {names:?}");
    assert!(!names.iter().any(|n| n == "foo.pdf"), "old casing must not be listed separately: {names:?}");
    assert_eq!(names, vec!["Foo.pdf".to_string()]);
    let cased = tmp.join("Foo.pdf");
    assert_eq!(std::fs::read(&cased).unwrap(), bytes);
    assert_eq!(rt.state.tabs[0].title, "Foo.pdf");
    assert_eq!(rt.state.tabs[0].path, std::fs::canonicalize(&cased).unwrap());
}

#[test]
fn rename_excluded_for_start_untitled_and_sample_tabs() {
    let tmp = TempDir::new("exclude");
    let pdf = tmp.write("doc.pdf", &pdf_bytes(1));
    let mut rt = runtime();
    open_paths(&mut rt, &[pdf]);
    let id = rt.state.tabs[0].id;
    let original_path = rt.state.tabs[0].path.clone();

    let cmd = crate::commands::by_id("rename-file").expect("rename-file command exists");
    assert_eq!(cmd.id(), "rename-file");
    assert_eq!(cmd.menu(), "File");

    let sample_path = std::env::temp_dir().join("sample").join("Sample.pdf");
    {
        let s = &mut rt.state;
        assert!(crate::rename::can_rename_tab(s, &s.tabs[0]), "real file tab can rename");
        assert!(crate::rename::can_rename(s));
        assert_eq!(cmd.is_enabled(s), crate::rename::can_rename(s));

        s.tabs[0].start = true;
        assert!(!crate::rename::can_rename_tab(s, &s.tabs[0]), "Start tab cannot rename");
        assert!(!crate::rename::can_rename(s));
        assert_eq!(cmd.is_enabled(s), crate::rename::can_rename(s));
        assert!(!cmd.is_enabled(s));
        s.tabs[0].start = false;

        s.tabs[0].edit.untitled = true;
        assert!(!crate::rename::can_rename_tab(s, &s.tabs[0]), "untitled tab cannot rename");
        assert!(!crate::rename::can_rename(s));
        assert_eq!(cmd.is_enabled(s), crate::rename::can_rename(s));
        assert!(!cmd.is_enabled(s));
        s.tabs[0].edit.untitled = false;

        s.tabs[0].path = sample_path.clone();
        assert!(crate::start::is_sample_path(s, &sample_path), "sample path recognized");
        assert!(!crate::rename::can_rename_tab(s, &s.tabs[0]), "built-in sample cannot rename");
        assert!(!crate::rename::can_rename(s));
        assert_eq!(cmd.is_enabled(s), crate::rename::can_rename(s));
        assert!(!cmd.is_enabled(s));
        s.tabs[0].path = original_path;

        assert_eq!(s.tabs[0].id, id);
        assert!(crate::rename::can_rename_tab(s, &s.tabs[0]));
        assert!(cmd.is_enabled(s));
    }
}

#[test]
fn rename_large_mapped_pdf_succeeds() {
    let tmp = TempDir::new("large");
    let target = reader_core::document::MAP_ABOVE as usize + 4096;
    let base = large_pdf(0).len();
    let pad = target.saturating_sub(base);
    let bytes = large_pdf(pad);
    assert!(bytes.len() > reader_core::document::MAP_ABOVE as usize, "fixture must exceed map threshold: {}", bytes.len());
    let path = tmp.write("large.pdf", &bytes);

    let doc = Document::open(&path).expect("open mapped pdf");
    assert_eq!(doc.page_count(), 1);
    assert!(doc.page_size(0).is_ok());

    let renamed = tmp.join("renamed.pdf");
    let returned = crate::files::rename_file(&path, &renamed, false).expect("rename mapped pdf");
    assert_eq!(returned, std::fs::canonicalize(&renamed).unwrap());
    assert!(renamed.exists());
    assert!(!path.exists());

    let cased = tmp.join("Renamed.pdf");
    let returned_cased = crate::files::rename_file(&renamed, &cased, true).expect("case-only rename mapped pdf");
    assert_eq!(returned_cased, std::fs::canonicalize(&cased).unwrap());
    let names = dir_names(tmp.path());
    assert!(names.iter().any(|n| n == "Renamed.pdf"), "exact cased name listed: {names:?}");
    assert!(!names.iter().any(|n| n == "renamed.pdf"), "old casing not listed: {names:?}");

    assert_eq!(doc.page_count(), 1, "live mapped document stays usable");
    let bmp = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).expect("mapped document renders page 0");
    assert!(bmp.width > 0 && bmp.height > 0, "rendered page has pixels");
}

#[test]
fn rename_dialog_a11y_audit_clean_with_and_without_error_at_scales_and_rtl() {
    let tmp = TempDir::new("a11y");
    let pdf = tmp.write("audit.pdf", &pdf_bytes(1));

    for scale in [1.0_f32, 1.5_f32] {
        let mut rt = runtime();
        if (scale - 1.0).abs() > 1e-4 {
            rt.set_system_text_scale(scale);
            settle(&mut rt);
        }
        open_paths(&mut rt, std::slice::from_ref(&pdf));
        let id = rt.state.tabs[0].id;
        assert!(rt.find(&format!("tab-title-{id}")).is_some(), "active tab title trigger mounted at scale {scale}");
        assert_audit_clean(&format!("viewer with tab title trigger at scale {scale}"), &rt);

        open_rename_via_title(&mut rt, id);
        assert!(rt.find("rename-file-error").is_none(), "no validation error initially");
        assert_audit_clean(&format!("rename dialog no error at scale {scale}"), &rt);

        press_key(&mut rt, rune::Key::Backspace);
        assert!(rt.find("rename-file-error").is_some(), "empty name renders inline error");
        assert_audit_clean(&format!("rename dialog with error at scale {scale}"), &rt);
    }

    // RTL dialog in a dedicated runtime with explicit Direction::Rtl, without and with error.
    for with_error in [false, true] {
        crate::init_headless_process();
        let mut app = crate::app::init_headless();
        app.tabs.clear();
        app.active = 0;
        app.recent.clear();
        app.recents = Default::default();
        app.reading_docs.clear();
        app.folds.clear();
        app.dirs = None;
        app.bench = true;
        let mut tab = crate::tab::Tab::new(1, pdf.clone());
        tab.doc = Some(Document::open(&pdf).expect("open fixture"));
        app.tabs.push(tab);
        let id = app.tabs[0].id;
        let mut tx = rune::Tx::default();
        crate::rename::open_for_tab(&mut app, id, &mut tx);
        assert!(app.rename.is_some(), "rename opened for RTL runtime");
        if with_error {
            app.rename.as_mut().unwrap().name = rune::TextEdit::new("..");
        }
        let mut rt = rune::Runtime::new(
            app,
            |s: &App, _: &mut rune::Cx<App>| -> El {
                let k = crate::chrome::kit(false);
                let mut layer = Vec::new();
                crate::rename::dialog(s, k, &mut layer);
                rune::col()
                    .key("rtl-root")
                    .dir(rune::Direction::Rtl)
                    .w_full()
                    .h_full()
                    .fill(k.c.bg_deep)
                    .children(layer)
            },
            (1000.0, 700.0),
            rune::Env::new(false, 1.0),
        );
        rt.frame(FRAME);
        rt.frame(FRAME);
        let label = if with_error { "rename dialog RTL with error" } else { "rename dialog RTL" };
        assert_audit_clean(label, &rt);
        let mut keys = vec!["rename-file-input", "rename-file-cancel", "rename-file-apply"];
        if with_error {
            assert!(rt.presented("rename-file-error").is_some(), "RTL error rendered");
            keys.push("rename-file-error");
        }
        for key in keys {
            let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("{label}: {key} not presented"));
            assert!(rect[2] > 0.0 && rect[3] > 0.0, "{label}: {key} has non-zero bounds: {rect:?}");
            assert!(
                rect[0] >= -0.5 && rect[1] >= -0.5 && rect[0] + rect[2] <= 1000.5 && rect[1] + rect[3] <= 700.5,
                "{label}: {key} stays inside the window: {rect:?}"
            );
        }
    }
}
