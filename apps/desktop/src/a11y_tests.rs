//! Headless accessibility audit and accessibility-tree tests across the desktop app's surfaces.
#![cfg(test)]

use crate::app::App;
use crate::edit::accessibility::Pane;
use crate::tab::Tab;
use reader_core::Document;
use rune::rune_json::Value;
use rune::A11yIssue;
use reader_i18n::t;
use std::path::PathBuf;
use std::sync::Arc;

const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;

fn runtime_with(dark: bool) -> rune::Runtime<App> {
    crate::init_headless_process();
    let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(dark, 1.0));
    // Test harness argv can look like a file to open, and the machine's session may have recents:
    // start from a deterministic empty home.
    rt.update(|s, _| {
        s.tabs.clear();
        s.active = 0;
        s.recent.clear();
        s.recents = Default::default();
    });
    rt
}

fn runtime() -> rune::Runtime<App> {
    runtime_with(false)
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

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// A three-page PDF with text, an outline and a link.
fn rich_pdf() -> Vec<u8> {
    let p1 = "BT /F1 24 Tf 72 700 Td (Hello World) Tj ET\nBT /F1 12 Tf 72 660 Td (Alpha beta gamma delta) Tj ET";
    let p2 = "BT /F1 24 Tf 72 700 Td (Second page content) Tj ET\nBT /F1 12 Tf 72 660 Td (Beta gamma returns) Tj ET";
    let p3 = "BT /F1 24 Tf 72 700 Td (Third page words) Tj ET";
    build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /Outlines 11 0 R /PageMode /UseOutlines >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 6 0 R /Annots [10 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 7 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 8 0 R >>".into(),
        stream(p1),
        stream(p2),
        stream(p3),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [60 640 320 680] /Border [0 0 0] /Dest [4 0 R /Fit] >>".into(),
        "<< /Type /Outlines /First 12 0 R /Last 13 0 R /Count 2 >>".into(),
        "<< /Title (Chapter One) /Parent 11 0 R /Next 13 0 R /Dest [3 0 R /Fit] >>".into(),
        "<< /Title (Chapter Two) /Parent 11 0 R /Prev 12 0 R /Dest [4 0 R /Fit] >>".into(),
    ])
}

fn open_pdf(rt: &mut rune::Runtime<App>, bytes: Vec<u8>) {
    let doc = Document::from_bytes(bytes, None).expect("open fixture pdf");
    let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
    let outline = crate::app::outline_rows(&doc.outline());
    assert!(!outline.is_empty(), "fixture has an outline");
    rt.update(move |s, _| {
        s.tabs.clear();
        s.active = 0;
        s.scale = 1.0;
        s.text_scale = 1.0;
        s.viewport = [WINDOW.0, WINDOW.1];
        s.canvas = s.viewport;
        let mut tab = Tab::new(1, PathBuf::from("fixture.pdf"));
        tab.title = "fixture.pdf".into();
        tab.doc = Some(doc);
        tab.outline = outline;
        tab.outline_loaded = true;
        tab.ov.rebuild(&tab.outline, false);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, s.viewport, s.scale);
        tab.view.viewport = s.viewport;
        tab.view.fit = crate::tab::Fit::None;
        tab.view.placed = true;
        s.tabs = vec![tab];
    });
    settle(rt);
}

fn with_pdf(dark: bool) -> rune::Runtime<App> {
    let mut rt = runtime_with(dark);
    settle(&mut rt);
    open_pdf(&mut rt, rich_pdf());
    rt
}

fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_key(c, key))
}

fn shortcut_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    find_key(v, key)?.get("shortcut")?.as_str()
}

#[test]
fn home_audit_clean_in_light_and_dark() {
    for dark in [false, true] {
        let mut rt = runtime_with(dark);
        settle(&mut rt);
        assert_audit_clean(&format!("home dark={dark}"), &rt);
        let tree = rt.accessibility_json();
        assert!(find_key(&tree, "empty").is_some(), "home screen mounted");
    }
}

#[test]
fn viewer_audit_clean_in_light_and_dark() {
    for dark in [false, true] {
        let rt = with_pdf(dark);
        assert_audit_clean(&format!("viewer dark={dark}"), &rt);
        let tree = rt.accessibility_json();
        let doc = find_key(&tree, "document").expect("document region");
        assert_eq!(doc.get("role").and_then(|v| v.as_str()), Some("document"));
    }
}

#[test]
fn search_bar_audit_clean_with_hits_and_no_matches() {
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| {
            s.search_open = true;
            s.search_edit.text = "gamma".into();
            let t = s.tab_mut().unwrap();
            t.search.query = "gamma".into();
            t.search.pages.insert(0, 1);
            t.search.pages.insert(1, 2);
            t.search.current = Some((0, 0));
            t.search.done = true;
        });
        settle(&mut rt);
        assert_audit_clean("search hits", &rt);
    }
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| {
            s.search_open = true;
            s.search_edit.text = "zzzznothing".into();
            let t = s.tab_mut().unwrap();
            t.search.query = "zzzznothing".into();
            t.search.done = true;
        });
        settle(&mut rt);
        assert_audit_clean("search no matches", &rt);
    }
}

#[test]
fn sidebar_outline_filtered_and_pages_audit_clean() {
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| crate::edit::show_panel(s, crate::edit::Panel::Outline));
        settle(&mut rt);
        assert_audit_clean("sidebar outline", &rt);
        let tree = rt.accessibility_json();
        assert!(find_key(&tree, "o0").is_some(), "outline row mounted");
    }
    {
        let mut rt = with_pdf(false);
        rt.update(|s, tx| {
            crate::edit::show_panel(s, crate::edit::Panel::Outline);
            crate::outline::filter_open(s, tx);
        });
        settle(&mut rt);
        rt.key(rune::KeyEvent { key: rune::Key::Text("one".into()), mods: rune::Mods::default() });
        settle(&mut rt);
        assert!(rt.state.tab().is_some_and(|t| t.ov.filtering()), "outline filter active");
        assert_audit_clean("sidebar outline filtered", &rt);
    }
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| crate::edit::show_panel(s, crate::edit::Panel::Pages));
        settle(&mut rt);
        assert_audit_clean("sidebar pages", &rt);
        let tree = rt.accessibility_json();
        assert!(find_key(&tree, "p0").is_some(), "thumbnail row mounted");
    }
}

#[test]
fn outline_truncated_title_tooltip_gating_sanitization_and_a11y() {
    use crate::edit::bookmarks;
    use crate::tab::OutlineRow;
    use reader_core::outline::OutlineSource;
    use reader_ops::edit::outline::{Entry, Target};

    fn hover_tip(rt: &mut rune::Runtime<App>, key: &str) -> Option<String> {
        let rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("missing row {key}"));
        let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_move(-10.0, -10.0);
        rt.frame(FRAME);
        rt.pointer_move(cx, cy);
        rt.frame(FRAME);
        rt.frame(FRAME);
        rt.frame(rt.help_delay.max(0.6) + 0.1);
        rt.help_tooltip().map(|(t, _)| t.to_owned())
    }

    let short = "Intro";
    let medium = "Chapter 2: Outline Title Truncated Narrow";
    let delim_raw = "Section 3: Untrusted\u{1f}Ctrl+K\u{1e}Injected Row Long Enough To Truncate Everywhere In Sidebar";
    let delim_clean = "Section 3: Untrusted Ctrl+K Injected Row Long Enough To Truncate Everywhere In Sidebar";
    let blank = "                                                                              ";

    let mut rt = with_pdf(false);
    rt.update(move |s, _| {
        s.sidebar = true;
        s.sidebar_w = crate::chrome::SIDEBAR_MIN_W;
        crate::edit::show_panel(s, crate::edit::Panel::Outline);
        let tab = s.tab_mut().unwrap();
        tab.outline = vec![
            OutlineRow { depth: 0, title: short.into(), page: Some(0), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: medium.into(), page: Some(1), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: delim_raw.into(), page: Some(2), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: blank.into(), page: Some(2), top: None, open: true, action: None },
        ];
        tab.ov.rebuild(&tab.outline, false);
    });
    settle(&mut rt);

    // Regular outline: short has no tooltip, truncated shows full title, delimiters are sanitized, blank has none.
    assert_eq!(hover_tip(&mut rt, "o0"), None);
    assert_eq!(hover_tip(&mut rt, "o1").as_deref(), Some(medium));
    let sanitized = hover_tip(&mut rt, "o2").expect("truncated sanitized row tooltip");
    assert_eq!(sanitized, delim_clean);
    assert!(!sanitized.contains('\u{1e}') && !sanitized.contains('\u{1f}'));
    assert_eq!(hover_tip(&mut rt, "o3"), None);
    assert_audit_clean("outline truncated regular", &rt);

    // Renaming a truncated row suppresses its tooltip and introduces no tooltip/row a11y issues
    // (ignoring Rune's pre-existing small-target height on SidebarRow's inline "rename" input).
    rt.update(|s, _| bookmarks::rename(s, 1));
    settle(&mut rt);
    assert_eq!(hover_tip(&mut rt, "o1"), None);
    let rename_issues: Vec<_> = rt
        .a11y_audit()
        .into_iter()
        .filter(|i| !(i.rule == rune::A11yAuditRule::SmallTarget && i.key.as_deref() == Some("rename")))
        .collect();
    assert!(rename_issues.is_empty(), "unexpected a11y issues while renaming: {rename_issues:?}");
    rt.update(|s, _| bookmarks::rename_cancel(s));
    settle(&mut rt);

    // Widening the sidebar so the medium title fits removes its tooltip.
    rt.update(|s, _| s.sidebar_w = crate::chrome::SIDEBAR_MAX_W);
    settle(&mut rt);
    assert_eq!(hover_tip(&mut rt, "o1"), None);
    rt.update(|s, _| s.sidebar_w = crate::chrome::SIDEBAR_MIN_W);
    settle(&mut rt);

    // Filtered outline: truncated matching row still exposes full title tooltip.
    rt.update(|s, tx| {
        crate::outline::filter_open(s, tx);
        s.edit.ol.filter = rune::TextEdit::new("Truncated");
        crate::outline::filter_changed(s);
    });
    settle(&mut rt);
    assert_eq!(hover_tip(&mut rt, "o0").as_deref(), Some(medium));
    assert_audit_clean("outline truncated filtered", &rt);
    rt.update(crate::outline::filter_close);
    settle(&mut rt);

    // Generated outline preview: truncated row exposes full title, short row does not.
    rt.update(move |s, _| {
        let tab_id = s.tab().unwrap().id;
        let rows = vec![
            OutlineRow { depth: 0, title: short.into(), page: Some(0), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: medium.into(), page: Some(1), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: delim_raw.into(), page: Some(2), top: None, open: true, action: None },
            OutlineRow { depth: 0, title: blank.into(), page: Some(2), top: None, open: true, action: None },
        ];
        let off = vec![false; rows.len()];
        let items = rows
            .iter()
            .map(|r| Entry {
                title: r.title.clone(),
                target: Target::None,
                open: true,
                children: Vec::new(),
                style: Vec::new(),
                id: None,
            })
            .collect();
        s.edit.ol.preview = Some(bookmarks::Preview {
            tab: tab_id,
            found: vec![bookmarks::Found { source: OutlineSource::Text, items, rows, off }],
            pick: 0,
        });
    });
    settle(&mut rt);
    assert_eq!(hover_tip(&mut rt, "o0"), None);
    assert_eq!(hover_tip(&mut rt, "o1").as_deref(), Some(medium));
    assert_eq!(hover_tip(&mut rt, "o2").as_deref(), Some(delim_clean));
    assert_audit_clean("outline truncated preview", &rt);
    rt.update(|s, _| s.edit.ol.preview = None);
    settle(&mut rt);

    // Reading-mode Contents: truncated row exposes full title, short row does not.
    rt.update(|s, _| {
        crate::reading::toggle(s);
        s.sidebar = true;
    });
    settle(&mut rt);
    assert_eq!(hover_tip(&mut rt, "c0"), None);
    assert_eq!(hover_tip(&mut rt, "c1").as_deref(), Some(medium));
    assert_eq!(hover_tip(&mut rt, "c2").as_deref(), Some(delim_clean));
    assert_audit_clean("outline truncated reading contents", &rt);
}

#[test]
fn command_palette_audit_clean_and_exposes_shortcuts() {
    let mut rt = with_pdf(false);
    rt.update(crate::palette::open);
    settle(&mut rt);
    assert_audit_clean("palette", &rt);
    let tree = rt.accessibility_json();
    let zoom = find_key(&tree, "cmd-zoom-in").expect("palette zoom command");
    assert_eq!(zoom.get("role").and_then(|v| v.as_str()), Some("list-box-option"));
    assert!(zoom.get("shortcut").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
    assert!(shortcut_of(&tree, "cmd-find").is_some_and(|s| !s.is_empty()));
    rt.key(rune::KeyEvent { key: rune::Key::Text("zoom".into()), mods: rune::Mods::default() });
    settle(&mut rt);
    assert_audit_clean("palette query", &rt);
    let tree = rt.accessibility_json();
    assert!(shortcut_of(&tree, "cmd-zoom-in").is_some(), "filtered command keeps its shortcut");
}

#[test]
fn toolbox_audit_clean_and_exposes_shortcuts() {
    let mut rt = with_pdf(false);
    rt.update(crate::toolbox::toggle);
    settle(&mut rt);
    assert_audit_clean("toolbox", &rt);
    let tree = rt.accessibility_json();
    let insert = find_key(&tree, "all-tools-insert").expect("all-tools insert entry");
    assert!(insert.get("shortcut").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
}

#[test]
fn settings_pages_audit_clean() {
    for dark in [false, true] {
        for page in ["general", "appearance", "shortcuts"] {
            let mut rt = runtime_with(dark);
            rt.update(|s, tx| crate::settings::open_at(s, page, tx));
            settle(&mut rt);
            assert_audit_clean(&format!("settings {page} dark={dark}"), &rt);
        }
    }
}

#[test]
fn settings_shortcuts_changed_and_locked_rows_audit_clean() {
    let platform = match rune::KeyPlatform::current() {
        rune::KeyPlatform::Mac => "macos",
        rune::KeyPlatform::Windows => "windows",
        _ => "linux",
    };
    let toml = format!("version = 1\n[shortcuts.{platform}]\npaste = \"none\"\n");
    crate::keymap::with_test_keymap(&toml, || {
        let mut rt = runtime();
        rt.update(|s, tx| crate::settings::open_at(s, "shortcuts", tx));
        settle(&mut rt);
        assert_audit_clean("settings shortcuts changed row", &rt);
        let tree = rt.accessibility_json();
        assert!(find_key(&tree, "sc-reset-paste").is_some(), "changed row shows Reset");
        // On macOS/Windows some rows are system-owned and rendered locked (not focusable).
        let locked: Vec<&str> = crate::commands::all()
            .iter()
            .filter(|c| crate::keymap::system_owned(c.id()))
            .map(|c| c.id())
            .collect();
        for id in locked {
            let key = format!("sc-{id}");
            let node = find_key(&tree, &key).unwrap_or_else(|| panic!("locked shortcut row {key} mounted"));
            let states = node.get("states").and_then(|v| v.as_array()).is_some_and(|a| {
                a.iter().any(|s| s.as_str() == Some("disabled"))
            });
            assert!(states, "locked row {key} is announced disabled");
        }
    });
}

#[test]
fn properties_dialogs_audit_clean() {
    {
        let mut rt = with_pdf(false);
        rt.update(|s, tx| crate::edit::document::open(s, crate::edit::document::Which::Properties, tx));
        settle(&mut rt);
        assert_audit_clean("properties info", &rt);
    }
    for tab in [
        crate::edit::document::PropsTab::Security,
        crate::edit::document::PropsTab::Fonts,
        crate::edit::document::PropsTab::Attachments,
        crate::edit::document::PropsTab::Pages,
    ] {
        let mut rt = with_pdf(false);
        rt.update(move |s, tx| crate::edit::document::open_properties_tab(s, tab, false, tx));
        settle(&mut rt);
        assert_audit_clean(&format!("properties {tab:?}"), &rt);
    }
}

fn status_check(id: &str, status: reader_ops::inspect::CheckStatus, section: reader_ops::inspect::CheckSection) -> reader_ops::inspect::StandardCheck {
    reader_ops::inspect::StandardCheck {
        id: id.to_string(),
        section,
        title: format!("Check {id}"),
        rule: "7.1".into(),
        status,
        value: String::new(),
        auto_fixable: false,
        guided_fixable: false,
        instances: Vec::new(),
    }
}

fn synthetic_figure(i: usize) -> reader_ops::inspect::FigureMissingAlt {
    reader_ops::inspect::FigureMissingAlt {
        page: i / 10 + 1,
        index: i % 10,
        display_index: i % 10 + 1,
        bbox: None,
        elem_ref: None,
        label: "Figure".into(),
    }
}

fn dialog_report(n: usize) -> reader_ops::inspect::StandardsReport {
    use reader_ops::inspect::{CheckInstance, CheckSection, CheckStatus, StandardsReport};
    let mut figures = status_check("figures-alt", CheckStatus::Fail, CheckSection::Structure);
    figures.instances = vec![CheckInstance { page: 1, label: "Figure 1".into(), detail: None, bbox: None, elem_ref: None }];
    let mut claims = status_check("pdfua-claim", CheckStatus::Info, CheckSection::Claims);
    claims.value = "1".into();
    StandardsReport {
        checks: vec![
            claims,
            status_check("check-pass", CheckStatus::Pass, CheckSection::DocumentMetadata),
            status_check("check-fail", CheckStatus::Fail, CheckSection::DocumentMetadata),
            status_check("check-warn", CheckStatus::Warn, CheckSection::DocumentMetadata),
            figures,
        ],
        pass_count: 1,
        fail_count: 2,
        warn_count: 1,
        tagged_marked: true,
        has_struct_tree: true,
        display_doc_title: true,
        modify_permitted: true,
        figures_total: n,
        figures_missing_alt: (0..n).map(synthetic_figure).collect(),
        ..Default::default()
    }
}

#[test]
fn accessibility_dialog_audit_clean_on_findings_and_repair() {
    use reader_ops::inspect::{CheckSection, CheckStatus, StandardCheck, StandardsReport};
    for pane in [Pane::Findings, Pane::Repair] {
        let mut rt = with_pdf(false);
        rt.update(move |s, _| {
            let mark = s.tab().and_then(|t| t.edit.editor.as_ref().map(|e| e.doc.state_mark())).unwrap_or(0);
            let mut report: StandardsReport = dialog_report(2);
            if pane == Pane::Repair {
                report.checks = vec![StandardCheck {
                    id: "figures-alt".into(),
                    section: CheckSection::Structure,
                    title: "Figures have alternative text".into(),
                    rule: "7.3".into(),
                    status: CheckStatus::Fail,
                    value: String::new(),
                    auto_fixable: false,
                    guided_fixable: true,
                    instances: Vec::new(),
                }];
            }
            s.edit.a11y.open = true;
            s.edit.a11y.pane = pane;
            s.edit.a11y.cached = Some((1, mark, Arc::new(report)));
        });
        rt.update(move |s, tx| crate::edit::accessibility::open(s, pane, tx));
        if pane == Pane::Repair {
            rt.update(|s, _| {
                s.edit.a11y.figure_alts.insert("1:0".into(), rune::TextEdit::new("image"));
            });
        }
        settle(&mut rt);
        assert_audit_clean(&format!("accessibility dialog {pane:?}"), &rt);
    }
}

#[test]
fn sign_dialog_audit_clean() {
    for mode in [0usize, 2] {
        let mut rt = with_pdf(false);
        rt.update(move |s, _| {
            let mut create = crate::edit::sign::Create::default();
            create.mode = mode;
            s.edit.sg.create = Some(create);
        });
        settle(&mut rt);
        assert_audit_clean(&format!("sign dialog mode={mode}"), &rt);
    }
}

#[test]
fn export_dialogs_audit_clean() {
    for kind in [
        crate::export::Kind::Markdown,
        crate::export::Kind::Text,
        crate::export::Kind::Word,
        crate::export::Kind::Excel,
    ] {
        let mut rt = with_pdf(false);
        rt.update(move |s, _| crate::export::open(s, kind));
        settle(&mut rt);
        assert_audit_clean(&format!("export {kind:?}"), &rt);
    }
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| crate::image_export::open_pages(s));
        settle(&mut rt);
        assert_audit_clean("image export pages", &rt);
    }
    {
        let mut rt = with_pdf(false);
        rt.update(|s, _| crate::image_export::open_embedded(s));
        settle(&mut rt);
        assert_audit_clean("image export embedded", &rt);
    }
}

#[test]
fn redact_dialog_audit_clean() {
    let mut rt = with_pdf(false);
    rt.update(|s, _| {
        crate::edit::redact::add(s, 0, [40.0, 600.0, 200.0, 740.0]);
        s.edit.rd.confirm = true;
    });
    settle(&mut rt);
    assert_audit_clean("redact confirm", &rt);
}

#[test]
fn about_and_whats_new_audit_clean() {
    {
        let mut rt = runtime();
        rt.update(crate::about::open);
        settle(&mut rt);
        assert_audit_clean("about", &rt);
    }
    {
        let mut rt = runtime();
        rt.update(crate::whats_new::open);
        settle(&mut rt);
        assert_audit_clean("whats_new", &rt);
    }
}

#[cfg(feature = "printing")]
#[test]
fn print_orientation_audit_clean() {
    for batch in [false, true] {
        let mut rt = with_pdf(false);
        rt.update(move |s, _| {
            if batch {
                s.print.batch_choice = Some(crate::print::Orientation::Auto);
            } else {
                s.print.choice = Some((1, crate::print::Orientation::Auto));
            }
        });
        settle(&mut rt);
        assert_audit_clean(&format!("print orientation batch={batch}"), &rt);
    }
}

#[test]
fn reading_mode_search_hits_emit_mark_role() {
    let mut rt = with_pdf(false);
    rt.update(|s, _| crate::reading::toggle(s));
    let mut ready = false;
    for _ in 0..3000 {
        rt.frame(FRAME);
        rt.settle_all();
        if rt.state.tab().is_some_and(|t| !t.reading.rows.is_empty()) {
            ready = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(ready, "reading mode rows loaded");
    assert!(crate::reading::active(&rt.state));
    rt.update(|s, _| {
        s.search_open = true;
        let tab = s.tab_mut().unwrap();
        tab.search.query = "gamma".into();
        tab.search.current = None;
        tab.search.done = true;
    });
    settle(&mut rt);
    assert_audit_clean("reading mode", &rt);
    fn highlighted_runs(rt: &rune::Runtime<App>) -> Vec<String> {
        rt.accessibility_tree()
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == rune::rune_a11y::Role::TextRun && n.is_highlighted())
            .filter_map(|(_, n)| n.value().map(str::to_string))
            .collect()
    }
    let marked = highlighted_runs(&rt);
    assert!(
        marked.iter().any(|t| t.contains("gamma")),
        "search hits mark matched text runs highlighted: {marked:?}"
    );
    assert!(
        rt.accessibility_tree().nodes.iter().all(|(_, n)| n.role() != rune::rune_a11y::Role::Mark),
        "search hits use highlighted runs instead of duplicate mark nodes"
    );
    let web = rt.a11y_json();
    assert!(web.contains("\"mk\":true"), "web mirror marks matched runs: {web}");
    rt.update(|s, _| {
        let tab = s.tab_mut().unwrap();
        tab.search.query.clear();
        tab.search.current = None;
    });
    settle(&mut rt);
    let marked = highlighted_runs(&rt);
    assert!(marked.is_empty(), "no highlighted runs without a query: {marked:?}");
    let web = rt.a11y_json();
    assert!(!web.contains("\"mk\":true"), "no marked web runs without a query: {web}");
}

#[test]
fn keyboard_shortcuts_are_exposed_in_the_accessibility_tree() {
    let mut rt = with_pdf(false);
    let tree = rt.accessibility_json();
    for (key, expect) in [("find", "find"), ("page", "go-to-page"), ("zoom-in", "zoom-in"), ("zoom-out", "zoom-out")] {
        let got = shortcut_of(&tree, key).unwrap_or_else(|| panic!("{key} has no shortcut in the a11y tree"));
        let want = crate::keymap::label(expect);
        assert!(!got.is_empty() && got == want, "{key}: shortcut {got:?} expected {want:?}");
    }
    // Make an edit so Undo appears, then undo once so Redo appears.
    rt.update(|s, _| {
        crate::edit::apply(s, reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).expect("rotate");
    });
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let undo = shortcut_of(&tree, "undo").expect("undo shortcut");
    assert_eq!(undo, crate::keymap::label("undo"));
    rt.update(crate::commands::undo);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let redo = shortcut_of(&tree, "redo").expect("redo shortcut");
    assert_eq!(redo, crate::keymap::label("redo"));
    // Palette option rows carry shortcut hints.
    rt.update(crate::palette::open);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let zoom = find_key(&tree, "cmd-zoom-in").expect("palette row");
    assert!(zoom.get("shortcut").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
    rt.update(|s, _| crate::palette::close(s));
    // All Tools entries carry shortcut hints where the command has one.
    rt.update(crate::toolbox::toggle);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert!(shortcut_of(&tree, "all-tools-insert").is_some_and(|s| !s.is_empty()));
}

#[test]
fn os_accessibility_preferences() {
    // System text scale 1.5: chrome scales and the audit stays clean on Home and Viewer.
    {
        let mut rt = runtime();
        rt.set_system_text_scale(1.5);
        settle(&mut rt);
        assert!((rt.zoom() - 1.5).abs() < 1e-3, "zoom {} expected 1.5", rt.zoom());
        assert_audit_clean("home text scale 1.5", &rt);
    }
    for dark in [false, true] {
        let mut rt = with_pdf(dark);
        rt.set_system_text_scale(1.5);
        settle(&mut rt);
        assert!((rt.zoom() - 1.5).abs() < 1e-3, "zoom {} expected 1.5", rt.zoom());
        assert_audit_clean(&format!("viewer text scale 1.5 dark={dark}"), &rt);
    }
    // Reduced Motion: the app sees it and a notched wheel lands without gliding.
    {
        let mut rt = with_pdf(false);
        rt.set_system_reduced_motion(true);
        settle(&mut rt);
        assert!(rt.state.reduced_motion.get(), "app observes Reduce Motion");
        assert_audit_clean("reduced motion", &rt);
        let (cx, cy) = {
            let c = rt.presented("canvas").expect("canvas").0;
            (c[0] + c[2] * 0.5, c[1] + c[3] * 0.5)
        };
        let before = rt.state.tab().unwrap().view.scroll[1];
        rt.pointer_move(cx, cy);
        rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).notch(true).at(cx, cy));
        rt.frame(FRAME);
        let tab = rt.state.tab().unwrap();
        assert!(tab.view.scroll[1] > before, "wheel moved the pages");
        assert!(!tab.view.notching(), "Reduce Motion lands the wheel immediately");
    }
    // Increased Contrast: selects the high-contrast kit, audit stays clean, and resets.
    {
        let mut rt = with_pdf(false);
        rt.set_system_increased_contrast(true);
        settle(&mut rt);
        assert!(crate::chrome::kit(false).is_increased_contrast(), "high-contrast kit active");
        assert_audit_clean("increased contrast", &rt);
        rt.set_system_increased_contrast(false);
        settle(&mut rt);
        assert!(!crate::chrome::kit(false).is_increased_contrast(), "high-contrast kit resets");
        assert_audit_clean("increased contrast reset", &rt);
    }
}

#[test]
fn polite_live_region_announcements() {
    let mut rt = runtime();
    rt.frame(0.0);
    rt.frame(FRAME);
    assert!(rt.take_announcements().is_empty(), "initial frame is silent");

    open_pdf(&mut rt, rich_pdf());
    rt.frame(0.0);
    rt.frame(FRAME);
    let opened = rt.take_announcements();
    assert!(opened.iter().all(|(_, region)| *region == rune::LiveRegion::Polite), "open announcements are polite: {opened:?}");

    // Page turn.
    rt.update(|s, _| s.tab_mut().unwrap().view.vis.current = 1);
    rt.frame(0.05);
    let turned = rt.take_announcements();
    assert_eq!(turned, vec![(t::mobile_page_of_count(2, 3), rune::LiveRegion::Polite)]);
    assert!(turned.iter().all(|(_, r)| *r == rune::LiveRegion::Polite));

    // Zoom change, past the post-open settle window.
    rt.frame(0.3);
    let _ = rt.take_announcements();
    rt.update(|s, _| s.zoom_step(true));
    rt.frame(0.05);
    let zoomed = rt.take_announcements();
    let zoom_msg = format!("{} {}", t::zoom(), t::zoom_percent(125));
    assert!(zoomed.iter().any(|(msg, _)| msg == &zoom_msg), "zoom announced: {zoomed:?}");
    assert!(zoomed.iter().all(|(_, r)| *r == rune::LiveRegion::Polite), "zoom announcements are polite: {zoomed:?}");

    // Search match count, then stepping to the next match.
    rt.frame(0.3);
    let _ = rt.take_announcements();
    rt.update(|s, _| {
        s.search_open = true;
        let t = s.tab_mut().unwrap();
        t.search.query = "gamma".into();
        t.search.pages.insert(0, 2);
        t.search.current = None;
        t.search.done = true;
    });
    rt.frame(0.05);
    let counted = rt.take_announcements();
    assert_eq!(counted, vec![(t::mobile_match_total(2), rune::LiveRegion::Polite)]);
    rt.update(|s, _| s.tab_mut().unwrap().search.current = Some((0, 0)));
    rt.frame(0.05);
    let stepped = rt.take_announcements();
    assert_eq!(stepped, vec![(t::mobile_match_count(1, 2), rune::LiveRegion::Polite)]);
    assert!(stepped.iter().all(|(_, r)| *r == rune::LiveRegion::Polite));
}

#[test]
fn announcements_from_fixture_are_not_spurious() {
    // Guard the open announcement above: the opened document is announced once, politely, and
    // repeating a frame does not announce again.
    let mut rt = runtime();
    rt.frame(0.0);
    open_pdf(&mut rt, rich_pdf());
    rt.frame(FRAME);
    let first = rt.take_announcements();
    assert!(first.iter().all(|(_, r)| *r == rune::LiveRegion::Polite));
    rt.frame(FRAME);
    assert!(rt.take_announcements().is_empty(), "no repeat announcement on an idle frame");
}
