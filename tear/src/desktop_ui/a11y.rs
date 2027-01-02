//! Accessibility (a11y) of the real desktop app driven through Rune's headless runtime:
//! tagged and untagged three-page PDF fixtures with links, system screen-reader overlay gating,
//! semantic roles and bounds, accessible link activation and pointer pass-through, polite page,
//! zoom, search and repair announcements, command palette shortcuts, reduced motion, increased
//! contrast, text scale, and the accessibility inspector's check rows and auto-repair.
//!
//! --plant-bug (`desktop-ui-a11y-drop-page-nodes`) strips the PDF page semantic overlay
//! (`page-a11y-*`) from the rendered view, so the live accessibility tree loses page semantics.
//! By --bug-name: `desktop-ui-a11y-nameless-control` injects an unlabeled visible button into
//! the rendered view so `a11y_audit()` catches `UnnamedControl`; `desktop-ui-a11y-silent-announce`
//! drains the host's polite announcements after each poll, simulating missing `tx.announce`.

use super::{FRAME, WINDOW};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::edit::accessibility::{self, Pane};
use reader_desktop::rune::a11y::{Action as A11yAction, Node, Role, TreeUpdate};
use reader_desktop::rune::{
    A11yIssue, AppSpec, Cx, El, ElementInfo, Env, Key, KeyEvent, LiveRegion, Mods, Runtime, Tx, el,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-a11y";
const BUG_DROP_PAGE_NODES: &str = "desktop-ui-a11y-drop-page-nodes";
const BUG_NAMELESS_CONTROL: &str = "desktop-ui-a11y-nameless-control";
const BUG_SILENT_ANNOUNCE: &str = "desktop-ui-a11y-silent-announce";
const PAGES: usize = 3;
const MAX_A11Y_PAGES: usize = reader_rune_view::a11y::MAX_A11Y_PAGES;

type Rt = Runtime<App>;

// ---- Inline PDF fixtures -----------------------------------------------------------------------

fn stream(dict: &str, body: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{body}\nendstream", body.len())
}

fn tagged_pdf() -> Vec<u8> {
    let page1 = "\
/H1 <</MCID 0>> BDC
BT /F1 24 Tf 40 740 Td (Quarterly Report) Tj ET
EMC
/P <</MCID 1>> BDC
BT /F1 12 Tf 40 700 Td (Summary paragraph text) Tj ET
EMC
/Figure <</MCID 2>> BDC
40 600 80 50 re f
EMC
/Lbl <</MCID 3>> BDC
BT /F1 12 Tf 40 540 Td (1.) Tj ET
EMC
/LBody <</MCID 4>> BDC
BT /F1 12 Tf 60 540 Td (First item) Tj ET
EMC
/TH <</MCID 5>> BDC
BT /F1 12 Tf 250 540 Td (Header) Tj ET
EMC
/TD <</MCID 6>> BDC
BT /F1 12 Tf 250 510 Td (Cell) Tj ET
EMC
/Link <</MCID 7>> BDC
BT /F1 12 Tf 40 460 Td (Go to page 2) Tj ET
EMC
";
    let page2 = "BT /F1 14 Tf 40 800 Td (Report page two) Tj ET";
    let page3 = "BT /F1 14 Tf 40 800 Td (Report page three) Tj ET";
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 7 0 R /StructParents 0 /Annots [24 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 22 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 23 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        stream("", page1),
        "<< /Type /StructTreeRoot /K [9 0 R] /ParentTree 25 0 R >>".to_string(),
        "<< /Type /StructElem /S /Document /P 8 0 R /K [10 0 R 11 0 R 12 0 R 13 0 R 17 0 R 21 0 R] >>".to_string(),
        "<< /Type /StructElem /S /H1 /P 9 0 R /Pg 3 0 R /K 0 >>".to_string(),
        "<< /Type /StructElem /S /P /P 9 0 R /Pg 3 0 R /K 1 >>".to_string(),
        "<< /Type /StructElem /S /Figure /P 9 0 R /Pg 3 0 R /K 2 /Alt (Revenue chart) /A << /O /Layout /BBox [40 600 120 650] >> >>".to_string(),
        "<< /Type /StructElem /S /L /P 9 0 R /K [14 0 R] >>".to_string(),
        "<< /Type /StructElem /S /LI /P 13 0 R /K [15 0 R 16 0 R] >>".to_string(),
        "<< /Type /StructElem /S /Lbl /P 14 0 R /Pg 3 0 R /K 3 >>".to_string(),
        "<< /Type /StructElem /S /LBody /P 14 0 R /Pg 3 0 R /K 4 >>".to_string(),
        "<< /Type /StructElem /S /Table /P 9 0 R /K [18 0 R] >>".to_string(),
        "<< /Type /StructElem /S /TR /P 17 0 R /K [19 0 R 20 0 R] >>".to_string(),
        "<< /Type /StructElem /S /TH /P 18 0 R /Pg 3 0 R /K 5 >>".to_string(),
        "<< /Type /StructElem /S /TD /P 18 0 R /Pg 3 0 R /K 6 >>".to_string(),
        "<< /Type /StructElem /S /Link /P 9 0 R /Pg 3 0 R /K [<< /Type /OBJR /Pg 3 0 R /Obj 24 0 R >> 7] >>".to_string(),
        stream("", page2),
        stream("", page3),
        "<< /Type /Annot /Subtype /Link /Rect [38 452 180 472] /Contents (Go to page 2) /Dest [4 0 R /Fit] /StructParent 1 >>".to_string(),
        "<< /Nums [0 [10 0 R 11 0 R null 15 0 R 16 0 R 19 0 R 20 0 R 21 0 R] 1 21 0 R] >>".to_string(),
    ];
    common::pdf(&objs)
}

fn untagged_pdf() -> Vec<u8> {
    let page1 = "\
BT /F1 14 Tf 40 740 Td (Alpha beta) Tj ET
BT /F1 14 Tf 40 720 Td (gamma delta) Tj ET
";
    let page2 = "\
BT /F1 14 Tf 40 800 Td (Gamma delta) Tj ET
BT /F1 14 Tf 40 780 Td (epsilon zeta) Tj ET
";
    let page3 = "\
BT /F1 14 Tf 40 800 Td (Epsilon zeta) Tj ET
BT /F1 14 Tf 40 780 Td (eta theta) Tj ET
";
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 7 0 R /Annots [9 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 8 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 900] /Resources << /Font << /F1 6 0 R >> >> /Contents 10 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        stream("", page1),
        stream("", page2),
        "<< /Type /Annot /Subtype /Link /Rect [38 706 220 734] /Contents (second line link) /Dest [4 0 R /Fit] >>".to_string(),
        stream("", page3),
    ];
    common::pdf(&objs)
}

// ---- View-level fault injection ----------------------------------------------------------------

fn strip_page_overlays(e: &mut El) {
    e.children.retain(|c| !c.key_ref().is_some_and(|k| k.starts_with("page-a11y-")));
    for c in &mut e.children {
        strip_page_overlays(c);
    }
}

fn view_drop_page_nodes(s: &App, cx: &mut Cx<App>) -> El {
    let mut root = reader_desktop::view(s, cx);
    strip_page_overlays(&mut root);
    root
}

fn view_nameless_control(s: &App, cx: &mut Cx<App>) -> El {
    let root = reader_desktop::view(s, cx);
    if s.tab().is_some_and(|t| t.doc.is_some()) {
        root.child(
            el()
                .key("planted-btn")
                .absolute(4.0, 4.0)
                .size(32.0, 32.0)
                .role("button")
                .on_press(|_: &mut App| {}),
        )
    } else {
        root
    }
}

fn build_app(bug: Option<&str>) -> reader_desktop::rune::App<App> {
    let view_fn: fn(&App, &mut Cx<App>) -> El = match bug {
        Some(BUG_DROP_PAGE_NODES) => view_drop_page_nodes,
        Some(BUG_NAMELESS_CONTROL) => view_nameless_control,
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
        .on_popup_menu(|s: &mut App, req: reader_desktop::rune::PopupMenuRequest, _tx: &mut Tx| {
            s.stop_key_scroll();
            s.popup = Some(req);
        })
        .on_rest(reader_desktop::rest::on_rest)
        .on_close_request(reader_desktop::edit::on_close_request)
        .on_quit_request(reader_desktop::edit::on_quit_request)
}

// ---- Model and actions -------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum DocKind {
    Tagged,
    Untagged,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    OpenTagged,
    OpenUntagged,
    ToggleScreenReader(bool),
    GoToPage(usize),
    ActivateLinkViaA11y,
    Search { query: String },
    NextMatch,
    SetZoom(f32),
    SetTextScale(f32),
    SetReducedMotion(bool),
    SetIncreasedContrast(bool),
    OpenPalette,
    CloseOverlay,
    OpenAccessibilityInspector,
    ApplyAutoRepair,
    PointerClickPage,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    doc: Option<DocKind>,
    screen_reader: bool,
    reduced_motion: bool,
    increased_contrast: bool,
    text_scale: f32,
    zoom: f32,
    palette_open: bool,
    inspector_open: bool,
    repair_applied: bool,
}

impl Default for Model {
    fn default() -> Self {
        Model {
            doc: None,
            screen_reader: false,
            reduced_motion: false,
            increased_contrast: false,
            text_scale: 1.0,
            zoom: 1.0,
            palette_open: false,
            inspector_open: false,
            repair_applied: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct AnnouncementSnap {
    text: String,
    politeness: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    screen_reader: bool,
    a11y_active: bool,
    doc: Option<DocKind>,
    page: Option<usize>,
    page_count: usize,
    zoom: f32,
    text_scale: f32,
    reduced_motion: bool,
    increased_contrast: bool,
    kit_increased_contrast: bool,
    overlay_keys: Vec<String>,
    palette_open: bool,
    palette_options: usize,
    palette_shortcut_options: usize,
    palette_find_shortcut: Option<String>,
    search_open: bool,
    search_query: String,
    search_total: usize,
    search_current: Option<usize>,
    find_next: bool,
    inspector_open: bool,
    report_fails: Option<usize>,
    inspector_pane: Option<u8>,
    apply_available: bool,
    repair_fixed_ids: usize,
    audit_issues: usize,
    announcements: Vec<AnnouncementSnap>,
}

fn snapshot(w: &World<'_, Model>) -> Option<Snap> {
    w.snapshot(HOST).cloned().and_then(|v| serde_json::from_value(v).ok())
}

// ---- Host --------------------------------------------------------------------------------------

struct Owner {
    rt: Rt,
    dir: PathBuf,
    open_seq: u32,
    untagged_dirty: bool,
}

type Job = Box<dyn FnOnce(&mut Owner) -> Result<Snap, Failure> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, Failure>>),
    Close(Sender<()>),
}

struct A11yApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
    last: Snap,
}

impl A11yApp {
    fn start(dir: PathBuf, bug: Option<String>) -> Result<A11yApp, Failure> {
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, bug, rx, ready))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let last = built.recv().map_err(|_| Failure::assert(HOST, "the app's thread stopped while starting"))??;
        Ok(A11yApp { tx, join: Some(join), last })
    }

    fn run<F>(&mut self, f: F) -> Result<Snap, Failure>
    where
        F: FnOnce(&mut Owner) -> Result<Snap, Failure> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx.send(Cmd::Run(Box::new(f), out)).map_err(|_| Failure::assert(HOST, "the app's thread is gone"))?;
        let snap = reply.recv().map_err(|_| Failure::assert(HOST, "the app's thread stopped"))??;
        self.last = snap.clone();
        Ok(snap)
    }
}

impl Drop for A11yApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

struct ResetGlobals;

impl Drop for ResetGlobals {
    fn drop(&mut self) {
        reset_globals();
    }
}

fn reset_globals() {
    reader_desktop::chrome::set_increased_contrast(false);
    for key in [
        "appearance",
        "page-theme",
        "dark-pages",
        "page-paper",
        "page-ink",
        "preserve-images",
        "arrow-key-navigation",
        "smooth-scroll",
        "language",
    ] {
        reader_desktop::config::set(key, None::<bool>);
    }
    reader_desktop::appearance::reread();
    reader_desktop::i18n::reread();
}

fn owner(dir: PathBuf, bug: Option<String>, rx: Receiver<Cmd>, ready: Sender<Result<Snap, Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    reset_globals();
    let _reset = ResetGlobals;
    reader_desktop::config::set("language", Some("en"));
    reader_desktop::i18n::reread();
    reader_desktop::chrome::set_increased_contrast(false);
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = build_app(bug.as_deref());
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        settle(&mut rt, false);
        let _ = rt.take_announcements();
        validate_active(&rt)?;
        Ok::<_, Failure>(Owner { rt, dir, open_seq: 0, untagged_dirty: false })
    }));
    let mut owner = match built {
        Ok(Ok(owner)) => owner,
        Ok(Err(f)) => {
            let _ = ready.send(Err(f));
            return;
        }
        Err(_) => {
            let _ = ready.send(Err(Failure::assert(HOST, "a panic starting the app")));
            return;
        }
    };
    let initial = snap_of(&owner.rt, &[]);
    if ready.send(Ok(initial)).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut owner)))
                    .unwrap_or_else(|_| Err(Failure::assert(HOST, "a panic in the app")));
                let _ = out.send(res);
            }
            Cmd::Close(out) => {
                drop(owner);
                let _ = out.send(());
                return;
            }
        }
    }
}

fn frame(rt: &mut Rt, dt: f64, silent: bool) {
    rt.frame(dt);
    if silent {
        let _ = rt.take_announcements();
    }
}

fn settle(rt: &mut Rt, silent: bool) {
    rt.invalidate();
    for _ in 0..4 {
        frame(rt, FRAME, silent);
        rt.settle_all();
    }
    frame(rt, FRAME, silent);
}

fn elapse(rt: &mut Rt, seconds: f64, silent: bool) {
    let mut left = seconds;
    while left > 1e-9 {
        let dt = left.min(FRAME);
        frame(rt, dt, silent);
        left -= dt;
    }
}

fn write_fixture(path: &Path, bytes: Vec<u8>) -> Result<(), Failure> {
    std::fs::write(path, bytes).map_err(|e| Failure::assert("a11y-fixture", format!("{}: {e}", path.display())))
}

fn fixture_path(owner: &mut Owner, kind: DocKind) -> Result<PathBuf, Failure> {
    match kind {
        DocKind::Tagged => {
            let p = owner.dir.join("tagged.pdf");
            if !p.exists() {
                write_fixture(&p, tagged_pdf())?;
            }
            Ok(p)
        }
        DocKind::Untagged => {
            let base = owner.dir.join("untagged.pdf");
            if owner.untagged_dirty {
                owner.open_seq += 1;
                let p = owner.dir.join(format!("untagged-{}.pdf", owner.open_seq));
                write_fixture(&p, untagged_pdf())?;
                owner.untagged_dirty = false;
                Ok(p)
            } else {
                if !base.exists() {
                    write_fixture(&base, untagged_pdf())?;
                }
                Ok(base)
            }
        }
    }
}

fn doc_kind_of(path: &Path) -> Option<DocKind> {
    let name = path.file_name()?.to_string_lossy();
    if name.starts_with("tagged") {
        Some(DocKind::Tagged)
    } else if name.starts_with("untagged") {
        Some(DocKind::Untagged)
    } else {
        None
    }
}

fn active_doc_kind(app: &App) -> Option<DocKind> {
    let tab = app.tab()?;
    tab.doc.as_ref()?;
    doc_kind_of(&tab.path)
}

fn active_page(app: &App) -> Option<usize> {
    let tab = app.tab()?;
    tab.doc.as_ref()?;
    Some(reader_desktop::reading::current_page(app).unwrap_or_else(|| tab.view.current_page(app.viewport)))
}

fn tree_node<'a>(tree: &'a TreeUpdate, key: &str) -> Option<&'a Node> {
    tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(_, n)| n)
}

fn find_role_label<'a>(tree: &'a TreeUpdate, role: Role, label: &str) -> Option<&'a Node> {
    tree.nodes
        .iter()
        .map(|(_, n)| n)
        .find(|n| n.role() == role && n.label() == Some(label))
}

fn find_role<'a>(tree: &'a TreeUpdate, role: Role) -> Option<&'a Node> {
    tree.nodes
        .iter()
        .map(|(_, n)| n)
        .find(|n| n.role() == role && n.label().is_some_and(|l| !l.trim().is_empty()))
}

fn check_node_bounds(n: &Node, what: &str) -> Result<(), Failure> {
    let b = n.bounds().ok_or_else(|| {
        Failure::assert(
            "a11y-node-bounds",
            format!("{what} has no bounds: role {:?} label {:?} key {:?}", n.role(), n.label(), n.author_id()),
        )
    })?;
    if !(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite()) || !(b.x1 > b.x0 && b.y1 > b.y0) {
        return Err(Failure::assert(
            "a11y-node-bounds",
            format!(
                "{what} has invalid bounds ({}, {}, {}, {}): role {:?} label {:?} key {:?}",
                b.x0,
                b.y0,
                b.x1,
                b.y1,
                n.role(),
                n.label(),
                n.author_id()
            ),
        ));
    }
    Ok(())
}

/// Like `check_node_bounds`, but allows `bounds() == None` when the viewport's `.a11y_clip()`
/// clipped the element completely outside the visible page region (for example after zooming in
/// around the viewport centre scrolls a top-of-page paragraph above the top edge). In that case
/// the element's unclipped layout rect must still be finite, non-empty, and disjoint from the
/// clipped page region.
fn check_page_child_bounds(rt: &Rt, n: &Node, _region: &Node, what: &str) -> Result<(), Failure> {
    if n.bounds().is_some() {
        return check_node_bounds(n, what);
    }
    let key = n.author_id().unwrap_or("");
    let els = rt.elements();
    let Some(info) = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)) else {
        return check_node_bounds(n, what);
    };
    let [x, y, w, h] = info.rect;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) || !(w > 0.0 && h > 0.0) {
        return Err(Failure::assert(
            "a11y-node-bounds",
            format!("{what} has invalid unclipped rect [{x}, {y}, {w}, {h}]: key {key:?}"),
        ));
    }
    // Compare in the same window-point coordinate space as ElementInfo::rect (AccessKit bounds
    // inside the viewport are shifted into the clipping ancestor's local origin).
    let Some(vp) = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("viewport")) else {
        return check_node_bounds(n, what);
    };
    let [vx, vy, vw, vh] = vp.rect;
    let disjoint = x + w <= vx + 0.5 || x >= vx + vw - 0.5 || y + h <= vy + 0.5 || y >= vy + vh - 0.5;
    if !disjoint {
        return Err(Failure::assert(
            "a11y-node-bounds",
            format!(
                "{what} has no a11y bounds despite overlapping viewport [{vx}, {vy}, {vw}, {vh}]: rect [{x}, {y}, {w}, {h}] key {key:?}"
            ),
        ));
    }
    Ok(())
}

fn tree_labels(tree: &TreeUpdate) -> Vec<(Option<&str>, String, Option<&str>)> {
    tree.nodes
        .iter()
        .map(|(_, n)| (n.author_id(), format!("{:?}", n.role()), n.label()))
        .collect()
}

fn format_issue(i: &A11yIssue) -> String {
    format!("{} key={:?} role={} detail={}", i.rule, i.key, i.role, i.detail)
}

fn validate_active(rt: &Rt) -> Result<(), Failure> {
    let app = &rt.state;
    let screen_reader = rt.system_screen_reader();
    let tree = rt.accessibility_tree();
    let audit = rt.a11y_audit();
    let overlay_keys: Vec<String> = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| n.author_id())
        .filter(|k| k.starts_with("page-a11y-"))
        .map(str::to_string)
        .collect();
    if app.a11y_active.get() != screen_reader {
        return Err(Failure::assert(
            "a11y-gate",
            format!("app a11y_active={} but system screen reader={screen_reader}", app.a11y_active.get()),
        ));
    }
    if !screen_reader && !overlay_keys.is_empty() {
        return Err(Failure::assert(
            "a11y-gate",
            format!("screen reader off but page overlay nodes present: {overlay_keys:?}"),
        ));
    }
    if overlay_keys.len() > MAX_A11Y_PAGES {
        return Err(Failure::assert(
            "a11y-page-cap",
            format!("{} page overlay regions exceed MAX_A11Y_PAGES {MAX_A11Y_PAGES}: {overlay_keys:?}", overlay_keys.len()),
        ));
    }
    let modal_open = app.palette.open || app.edit.a11y.open;
    if screen_reader
        && !modal_open
        && let Some(kind) = active_doc_kind(app)
    {
        let page = active_page(app)
            .ok_or_else(|| Failure::assert("a11y-page-nodes", "an open document has no active page".to_string()))?;
        let active_key = reader_rune_view::a11y::page_key(page);
        let region = tree_node(&tree, &active_key).ok_or_else(|| {
            Failure::assert(
                "a11y-page-nodes",
                format!("active page {page} has no {active_key} region node; overlay keys present: {overlay_keys:?}"),
            )
        })?;
        if region.role() != Role::Region {
            return Err(Failure::assert(
                "a11y-page-nodes",
                format!("{active_key} has role {:?}, expected Region", region.role()),
            ));
        }
        if region.label().is_none_or(|l| l.trim().is_empty()) {
            return Err(Failure::assert("a11y-page-nodes", format!("{active_key} has no label")));
        }
        check_node_bounds(region, &format!("active page region {active_key}"))?;
        match (kind, page) {
            (DocKind::Tagged, 0) => {
                let heading = find_role_label(&tree, Role::Heading, "Quarterly Report").ok_or_else(|| {
                    Failure::assert(
                        "a11y-tagged-heading",
                        format!("tagged page 0 lacks Heading 'Quarterly Report'; tree: {:?}", tree_labels(&tree)),
                    )
                })?;
                // AccessKit and Rune report heading levels 0-based: El::level(1) is Some(0).
                if heading.level() != Some(0) {
                    return Err(Failure::assert(
                        "a11y-tagged-heading",
                        format!("heading 'Quarterly Report' level {:?}, expected Some(0) for level 1", heading.level()),
                    ));
                }
                check_page_child_bounds(rt, heading, region, "tagged heading")?;
                let para = find_role_label(&tree, Role::Paragraph, "Summary paragraph text").ok_or_else(|| {
                    Failure::assert(
                        "a11y-tagged-paragraph",
                        format!("tagged page 0 lacks Paragraph 'Summary paragraph text'; tree: {:?}", tree_labels(&tree)),
                    )
                })?;
                check_page_child_bounds(rt, para, region, "tagged paragraph")?;
                let figure = find_role_label(&tree, Role::Figure, "Revenue chart").ok_or_else(|| {
                    Failure::assert(
                        "a11y-tagged-figure",
                        format!("tagged page 0 lacks Figure with /Alt 'Revenue chart'; tree: {:?}", tree_labels(&tree)),
                    )
                })?;
                check_page_child_bounds(rt, figure, region, "tagged figure")?;
                let link = find_role_label(&tree, Role::Link, "Go to page 2").ok_or_else(|| {
                    Failure::assert(
                        "a11y-tagged-link",
                        format!("tagged page 0 lacks Link 'Go to page 2'; tree: {:?}", tree_labels(&tree)),
                    )
                })?;
                check_page_child_bounds(rt, link, region, "tagged link")?;
            }
            (DocKind::Untagged, 0) => {
                let para = find_role(&tree, Role::Paragraph).ok_or_else(|| {
                    Failure::assert("a11y-untagged-paragraph", format!("untagged page 0 lacks Paragraph; tree: {:?}", tree_labels(&tree)))
                })?;
                check_page_child_bounds(rt, para, region, "untagged paragraph")?;
                let link = find_role(&tree, Role::Link).ok_or_else(|| {
                    Failure::assert("a11y-untagged-link", format!("untagged page 0 lacks Link; tree: {:?}", tree_labels(&tree)))
                })?;
                check_page_child_bounds(rt, link, region, "untagged link")?;
            }
            _ => {}
        }
    }
    let overlay_issues: Vec<String> = audit
        .iter()
        .filter(|i| i.key.as_deref().is_some_and(|k| k.starts_with("page-a11y-") || k.starts_with("a11y-")))
        .map(format_issue)
        .collect();
    if !overlay_issues.is_empty() {
        return Err(Failure::assert("a11y-overlay-audit", format!("overlay audit issues: {overlay_issues:?}")));
    }
    let structural: Vec<String> = audit
        .iter()
        .filter(|i| {
            matches!(
                format!("{}", i.rule).as_str(),
                "unnamed-control"
                    | "focus-role-mismatch"
                    | "unnamed-image"
                    | "label-in-name-mismatch"
                    | "duplicate-sibling-name"
                    | "small-target"
            )
        })
        .map(format_issue)
        .collect();
    if !structural.is_empty() {
        return Err(Failure::assert("a11y-audit", format!("a11y_audit issues: {structural:?}")));
    }
    Ok(())
}

fn snap_of(rt: &Rt, anns: &[(String, LiveRegion)]) -> Snap {
    let s = &rt.state;
    let tab = s.tab();
    let tree = rt.accessibility_tree();
    let overlay_keys: Vec<String> = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| n.author_id())
        .filter(|k| k.starts_with("page-a11y-"))
        .map(str::to_string)
        .collect();
    let palette_nodes: Vec<&Node> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.author_id().is_some_and(|k| k.starts_with("cmd-")))
        .map(|(_, n)| n)
        .collect();
    let palette_find_shortcut = tree_node(&tree, "cmd-find").and_then(|n| n.keyboard_shortcut()).map(str::to_string);
    let report = accessibility::cached_report(s);
    let search = tab.map(|t| (&t.search, t.search.total(), t.search.position()));
    Snap {
        screen_reader: rt.system_screen_reader(),
        a11y_active: s.a11y_active.get(),
        doc: active_doc_kind(s),
        page: active_page(s),
        page_count: tab.and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count()),
        zoom: tab.map_or(1.0, |t| t.view.user_zoom()),
        text_scale: rt.zoom(),
        reduced_motion: s.reduced_motion.get(),
        increased_contrast: reader_desktop::chrome::increased_contrast(),
        kit_increased_contrast: reader_desktop::chrome::kit(false).is_increased_contrast(),
        overlay_keys,
        palette_open: s.palette.open,
        palette_options: palette_nodes.len(),
        palette_shortcut_options: palette_nodes
            .iter()
            .filter(|n| n.keyboard_shortcut().is_some_and(|k| !k.trim().is_empty()))
            .count(),
        palette_find_shortcut,
        search_open: s.search_open,
        search_query: search.as_ref().map_or(String::new(), |(se, _, _)| se.query.clone()),
        search_total: search.as_ref().map_or(0, |(_, total, _)| *total),
        search_current: search.as_ref().and_then(|(_, _, pos)| *pos),
        find_next: rt.find("find-next").is_some(),
        inspector_open: s.edit.a11y.open,
        report_fails: report.map(|r| r.fail_count),
        inspector_pane: s.edit.a11y.open.then(|| match s.edit.a11y.pane {
            Pane::Findings => 0,
            Pane::Repair => 1,
        }),
        apply_available: rt.find("a11y-apply").is_some(),
        repair_fixed_ids: s.edit.a11y.fixed_ids.len(),
        audit_issues: rt.a11y_audit().len(),
        announcements: anns
            .iter()
            .map(|(t, h)| AnnouncementSnap {
                text: t.clone(),
                politeness: match h {
                    LiveRegion::Polite => "polite".into(),
                    _ => "assertive".into(),
                },
            })
            .collect(),
    }
}

enum AnnounceReq {
    Page { page: usize, count: usize },
    Zoom { pct: u32 },
    SearchNoMatches,
    SearchResult { total: usize, pos: Option<usize> },
    Match { pos: usize, total: usize },
    Repair { expected: String },
}

fn has_polite(anns: &[(String, LiveRegion)], pred: impl Fn(&str) -> bool) -> bool {
    anns.iter().any(|(t, h)| *h == LiveRegion::Polite && !t.trim().is_empty() && pred(t))
}

fn check_announcement(anns: &[(String, LiveRegion)], req: &AnnounceReq) -> Result<(), Failure> {
    let detail = format!("announcements: {anns:?}");
    match req {
        AnnounceReq::Page { page, count } => {
            let expected = format!("Page {} of {count}", page + 1);
            if !has_polite(anns, |t| t == expected) {
                return Err(Failure::assert("a11y-page-announce", format!("expected polite {expected:?}; {detail}")));
            }
        }
        AnnounceReq::Zoom { pct } => {
            let expected = format!("Zoom {pct}%");
            if !has_polite(anns, |t| t == expected) {
                return Err(Failure::assert("a11y-zoom-announce", format!("expected polite {expected:?}; {detail}")));
            }
        }
        AnnounceReq::SearchNoMatches => {
            if !has_polite(anns, |t| t == "No matches") {
                return Err(Failure::assert("a11y-search-announce", format!("expected polite 'No matches'; {detail}")));
            }
        }
        AnnounceReq::SearchResult { total, pos } => {
            let expected = match pos {
                Some(p) => format!("{} of {total}", p + 1),
                None => format!("{total} match{}", if *total == 1 { "" } else { "es" }),
            };
            if !has_polite(anns, |t| t == expected) {
                return Err(Failure::assert(
                    "a11y-search-announce",
                    format!("expected polite match count {expected:?}; {detail}"),
                ));
            }
        }
        AnnounceReq::Match { pos, total } => {
            let expected = format!("{} of {total}", pos + 1);
            if !has_polite(anns, |t| t == expected) {
                return Err(Failure::assert("a11y-search-announce", format!("expected polite {expected:?}; {detail}")));
            }
        }
        AnnounceReq::Repair { expected } => {
            if !has_polite(anns, |t| t == expected) {
                return Err(Failure::assert("a11y-repair-announce", format!("expected polite {expected:?}; {detail}")));
            }
        }
    }
    Ok(())
}

fn status_label(status: reader_ops::inspect::CheckStatus) -> &'static str {
    use reader_ops::inspect::CheckStatus::*;
    match status {
        Pass => "Pass",
        Fail => "Fail",
        Warn => "Warning",
        Info => "Info",
        NotApplicable => "Not applicable",
        Review => "Review",
    }
}

fn element_by_key(rt: &Rt, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn wait_cached(rt: &mut Rt, silent: bool) -> Result<(), Failure> {
    let start = Instant::now();
    loop {
        frame(rt, FRAME, silent);
        rt.settle_all();
        if rt.state.edit.a11y.open && accessibility::cached_report(&rt.state).is_some() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(Failure::assert("a11y-inspector", "the accessibility check did not finish".to_string()));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_repair_done(rt: &mut Rt, silent: bool) -> Result<(), Failure> {
    let start = Instant::now();
    loop {
        frame(rt, FRAME, silent);
        rt.settle_all();
        if rt.state.edit.a11y.repaired_key.is_some() && accessibility::cached_report(&rt.state).is_some() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(Failure::assert("a11y-repair", "the accessibility repair recheck did not finish".to_string()));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_search_done(rt: &mut Rt, query: &str, silent: bool) -> Result<(), Failure> {
    let start = Instant::now();
    loop {
        frame(rt, FRAME, silent);
        rt.settle_all();
        if let Some(tab) = rt.state.tab()
            && tab.search.next.is_none()
            && tab.search.query == query
            && tab.search.done
        {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(Failure::assert("a11y-search", format!("search for {query:?} did not finish")));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn type_text(rt: &mut Rt, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
}

fn apply(owner: &mut Owner, action: Action, silent: bool) -> Result<Snap, Failure> {
    let _ = owner.rt.take_announcements();
    let mut announce_req = None;
    match &action {
        Action::OpenTagged | Action::OpenUntagged => {
            let kind = if matches!(action, Action::OpenTagged) { DocKind::Tagged } else { DocKind::Untagged };
            let path = fixture_path(owner, kind)?;
            let open_path = path.clone();
            owner.rt.update(move |s, _| {
                reader_desktop::commands::close_search(s);
                s.sidebar = false;
                s.open_path(open_path);
                s.sidebar = false;
                s.set_zoom(1.0, None);
            });
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.4, silent);
            let got = active_doc_kind(&owner.rt.state);
            let pages = owner.rt.state.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count());
            if got != Some(kind) || pages != PAGES {
                return Err(Failure::assert(
                    "a11y-open",
                    format!("expected {kind:?} with {PAGES} pages, got {got:?} with {pages} pages ({})", path.display()),
                ));
            }
        }
        Action::ToggleScreenReader(on) => {
            owner.rt.set_system_screen_reader(*on);
            settle(&mut owner.rt, silent);
            if owner.rt.system_screen_reader() != *on {
                return Err(Failure::assert(
                    "a11y-screen-reader",
                    format!("system screen reader is {}, expected {on}", owner.rt.system_screen_reader()),
                ));
            }
        }
        Action::GoToPage(page) => {
            let page = *page;
            if active_page(&owner.rt.state).is_none() {
                return Err(Failure::assert("a11y-goto-page", "no document is open".to_string()));
            }
            if page >= PAGES {
                return Err(Failure::assert("a11y-goto-page", format!("page {page} out of range for {PAGES}-page fixture")));
            }
            let before = active_page(&owner.rt.state).unwrap();
            owner.rt.update(|s, _| s.go_to_page(page, None));
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.4, silent);
            let after = active_page(&owner.rt.state)
                .ok_or_else(|| Failure::assert("a11y-goto-page", "document closed during page turn".to_string()))?;
            if after != page {
                return Err(Failure::assert("a11y-goto-page", format!("go_to_page({page}) landed on page {after}")));
            }
            if after != before {
                announce_req = Some(AnnounceReq::Page { page: after, count: PAGES });
            }
        }
        Action::SetZoom(z) => {
            let z = *z;
            let before = {
                let active = owner
                    .rt
                    .state
                    .tab()
                    .filter(|t| t.doc.is_some())
                    .ok_or_else(|| Failure::assert("a11y-zoom", "no document is open".to_string()))?;
                active.view.user_zoom()
            };
            // Past the post-open identity quiet window so the settled zoom is announced.
            elapse(&mut owner.rt, 0.3, silent);
            let _ = owner.rt.take_announcements();
            owner.rt.update(|s, _| s.set_zoom(z, None));
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.4, silent);
            let after = owner.rt.state.tab().map_or(0.0, |t| t.view.user_zoom());
            if !after.is_finite() || (after - z).abs() > 0.01 {
                return Err(Failure::assert("a11y-zoom", format!("set_zoom({z}) gave user_zoom {after}")));
            }
            if (after - before).abs() > 0.001 {
                announce_req = Some(AnnounceReq::Zoom { pct: (after * 100.0).round() as u32 });
            }
        }
        Action::SetTextScale(scale) => {
            let scale = *scale;
            owner.rt.set_system_text_scale(scale);
            settle(&mut owner.rt, silent);
            let got = owner.rt.zoom();
            if (got - scale).abs() > 1e-3 {
                return Err(Failure::assert("a11y-text-scale", format!("text scale {scale} gave rt.zoom() {got}")));
            }
        }
        Action::SetReducedMotion(on) => {
            let on = *on;
            owner.rt.set_system_reduced_motion(on);
            settle(&mut owner.rt, silent);
            let got = owner.rt.state.reduced_motion.get();
            if got != on {
                return Err(Failure::assert("a11y-reduced-motion", format!("app reduced_motion is {got}, expected {on}")));
            }
        }
        Action::SetIncreasedContrast(on) => {
            let on = *on;
            owner.rt.set_system_increased_contrast(on);
            settle(&mut owner.rt, silent);
            let high = reader_desktop::chrome::increased_contrast();
            let kit = reader_desktop::chrome::kit(false).is_increased_contrast();
            if high != on || kit != on {
                return Err(Failure::assert(
                    "a11y-increased-contrast",
                    format!("increased_contrast()={high}, kit(false).is_increased_contrast()={kit}, expected {on}"),
                ));
            }
        }
        Action::OpenPalette => {
            if owner.rt.state.palette.open {
                return Err(Failure::assert("a11y-palette", "palette is already open".to_string()));
            }
            owner.rt.update(|s, tx| reader_desktop::palette::open(s, tx));
            settle(&mut owner.rt, silent);
            if !owner.rt.state.palette.open || owner.rt.find("palette").is_none() {
                return Err(Failure::assert("a11y-palette", "command palette did not open".to_string()));
            }
            let tree = owner.rt.accessibility_tree();
            let options = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.author_id().is_some_and(|k| k.starts_with("cmd-")))
                .count();
            if options == 0 {
                return Err(Failure::assert("a11y-palette", "command palette exposed no command options".to_string()));
            }
            let bound = tree.nodes.iter().any(|(_, n)| {
                n.author_id().is_some_and(|k| k.starts_with("cmd-")) && n.keyboard_shortcut().is_some_and(|s| !s.trim().is_empty())
            });
            if !bound {
                return Err(Failure::assert(
                    "a11y-palette-shortcut",
                    "no command palette option exposes a keyboard_shortcut".to_string(),
                ));
            }
            if active_doc_kind(&owner.rt.state).is_some() {
                let find = tree_node(&tree, "cmd-find");
                let shortcut = find.and_then(|n| n.keyboard_shortcut());
                if shortcut.is_none_or(|s| s.trim().is_empty()) {
                    return Err(Failure::assert(
                        "a11y-palette-shortcut",
                        format!("palette option cmd-find lacks keyboard_shortcut: {find:?} shortcut={shortcut:?}"),
                    ));
                }
            }
        }
        Action::CloseOverlay => {
            if owner.rt.state.palette.open {
                owner.rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                settle(&mut owner.rt, silent);
                if owner.rt.state.palette.open {
                    return Err(Failure::assert("a11y-palette-close", "Escape did not close the command palette".to_string()));
                }
            } else if owner.rt.state.edit.a11y.open {
                if owner.rt.find("a11y-close").is_some() {
                    owner
                        .rt
                        .try_click("a11y-close")
                        .map_err(|e| Failure::assert("a11y-inspector-close", format!("a11y-close: {e}")))?;
                } else if owner.rt.find("a11y-cancel").is_some() {
                    owner
                        .rt
                        .try_click("a11y-cancel")
                        .map_err(|e| Failure::assert("a11y-inspector-close", format!("a11y-cancel: {e}")))?;
                } else {
                    return Err(Failure::assert("a11y-inspector-close", "no close control in the accessibility inspector".to_string()));
                }
                settle(&mut owner.rt, silent);
                if owner.rt.state.edit.a11y.open {
                    return Err(Failure::assert("a11y-inspector-close", "the accessibility inspector stayed open".to_string()));
                }
            } else {
                return Err(Failure::assert("a11y-close-overlay", "no overlay is open".to_string()));
            }
        }
        Action::ActivateLinkViaA11y => {
            if !owner.rt.system_screen_reader() {
                return Err(Failure::assert("a11y-link-precondition", "screen reader is off".to_string()));
            }
            if active_page(&owner.rt.state) != Some(0) {
                return Err(Failure::assert(
                    "a11y-link-precondition",
                    format!("active page is {:?}, expected 0", active_page(&owner.rt.state)),
                ));
            }
            let tree = owner.rt.accessibility_tree();
            let key = tree
                .nodes
                .iter()
                .find_map(|(_, n)| n.author_id().filter(|k| k.starts_with("a11y-0-link-")).map(str::to_string))
                .ok_or_else(|| {
                    Failure::assert("a11y-link-activate", format!("no a11y-0-link-* node; tree: {:?}", tree_labels(&tree)))
                })?;
            let node = tree_node(&tree, &key).unwrap();
            if node.role() != Role::Link {
                return Err(Failure::assert("a11y-link-activate", format!("{key} role {:?}, expected Link", node.role())));
            }
            if !owner.rt.accessibility_action(&key, A11yAction::Click, None) {
                return Err(Failure::assert("a11y-link-activate", format!("accessibility_action({key}, Click) returned false")));
            }
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.4, silent);
            let after = active_page(&owner.rt.state);
            if after != Some(1) {
                return Err(Failure::assert(
                    "a11y-link-activate",
                    format!("activating {key} landed on page {after:?}, expected 1"),
                ));
            }
        }
        Action::PointerClickPage => {
            if !owner.rt.system_screen_reader() {
                return Err(Failure::assert("a11y-pointer-link", "screen reader is off".to_string()));
            }
            if active_page(&owner.rt.state) != Some(0) {
                return Err(Failure::assert(
                    "a11y-pointer-link",
                    format!("active page is {:?}, expected 0", active_page(&owner.rt.state)),
                ));
            }
            let tree = owner.rt.accessibility_tree();
            if tree_node(&tree, "page-a11y-0").is_none() {
                return Err(Failure::assert("a11y-pointer-link", "page-a11y-0 overlay missing before pointer click".to_string()));
            }
            let (sx, sy) = {
                let s = &owner.rt.state;
                let tab = s.tab().ok_or_else(|| Failure::assert("a11y-pointer-link", "no tab".to_string()))?;
                let doc = tab.doc.as_ref().ok_or_else(|| Failure::assert("a11y-pointer-link", "no document".to_string()))?;
                let link = doc
                    .links(0)
                    .into_iter()
                    .next()
                    .ok_or_else(|| Failure::assert("a11y-pointer-link", "page 0 has no link".to_string()))?;
                let lx = (link.rect[0] + link.rect[2]) * 0.5;
                let ly = (link.rect[1] + link.rect[3]) * 0.5;
                let r = tab.view.layout.page_rect(0);
                let z = tab.view.layout.zoom;
                let x = s.canvas_at[0] + r.x0 + lx * z - tab.view.scroll[0];
                let y = s.canvas_at[1] + r.y0 + ly * z - tab.view.scroll[1];
                let inside = x >= s.canvas_at[0] - 0.5
                    && x <= s.canvas_at[0] + s.viewport[0] + 0.5
                    && y >= s.canvas_at[1] - 0.5
                    && y <= s.canvas_at[1] + s.viewport[1] + 0.5;
                if !inside {
                    return Err(Failure::assert(
                        "a11y-pointer-link",
                        format!("link point ({x:.1},{y:.1}) outside canvas at {:?} size {:?}", s.canvas_at, s.viewport),
                    ));
                }
                (x, y)
            };
            owner.rt.pointer_move(sx, sy);
            frame(&mut owner.rt, FRAME, silent);
            owner.rt.pointer_down(sx, sy);
            frame(&mut owner.rt, FRAME, silent);
            owner.rt.pointer_up(sx, sy);
            settle(&mut owner.rt, silent);
            let after = active_page(&owner.rt.state);
            if after != Some(1) {
                return Err(Failure::assert(
                    "a11y-pointer-link",
                    format!("pointer click at ({sx:.1},{sy:.1}) on page 0's link landed on page {after:?}, expected 1"),
                ));
            }
        }
        Action::Search { query } => {
            if owner.rt.state.tab().is_none_or(|t| t.doc.is_none()) {
                return Err(Failure::assert("a11y-search", "no document is open".to_string()));
            }
            owner.rt.update(|s, _| reader_desktop::commands::close_search(s));
            settle(&mut owner.rt, silent);
            owner.rt.update(|s, tx| reader_desktop::commands::open_search(s, tx));
            settle(&mut owner.rt, silent);
            if !owner.rt.state.search_open {
                return Err(Failure::assert("a11y-search", "the find bar did not open".to_string()));
            }
            owner.rt.update(|_, tx| tx.focus("search", false));
            frame(&mut owner.rt, FRAME, silent);
            type_text(&mut owner.rt, query);
            settle(&mut owner.rt, silent);
            if owner.rt.state.search_edit.text != *query {
                return Err(Failure::assert(
                    "a11y-search",
                    format!("typing in find bar left {:?}, expected {query:?}", owner.rt.state.search_edit.text),
                ));
            }
            wait_search_done(&mut owner.rt, query, silent)?;
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.35, silent);
            let (total, pos) = {
                let tab = owner.rt.state.tab().ok_or_else(|| Failure::assert("a11y-search", "tab closed during search".to_string()))?;
                if owner.rt.state.search_edit.text != *query || tab.search.query != *query {
                    return Err(Failure::assert(
                        "a11y-search",
                        format!("search query changed: edit={:?}, search={:?}", owner.rt.state.search_edit.text, tab.search.query),
                    ));
                }
                (tab.search.total(), tab.search.position())
            };
            announce_req = Some(if total == 0 {
                AnnounceReq::SearchNoMatches
            } else {
                AnnounceReq::SearchResult { total, pos }
            });
        }
        Action::NextMatch => {
            if owner.rt.state.tab().is_none_or(|t| t.doc.is_none()) {
                return Err(Failure::assert("a11y-search", "no document is open".to_string()));
            }
            let before = owner
                .rt
                .state
                .tab()
                .map(|t| (t.search.total(), t.search.position()))
                .unwrap_or((0, None));
            if before.0 <= 1 || before.1.is_none() {
                return Err(Failure::assert(
                    "a11y-search",
                    format!("NextMatch needs an open multi-hit search, got total={} position={:?}", before.0, before.1),
                ));
            }
            owner
                .rt
                .try_click("find-next")
                .map_err(|e| Failure::assert("a11y-search", format!("find-next: {e}")))?;
            settle(&mut owner.rt, silent);
            elapse(&mut owner.rt, 0.35, silent);
            let (total, after) = owner
                .rt
                .state
                .tab()
                .map(|t| (t.search.total(), t.search.position()))
                .ok_or_else(|| Failure::assert("a11y-search", "tab closed while stepping matches".to_string()))?;
            let after = after.ok_or_else(|| Failure::assert("a11y-search", "stepping next match lost the current hit".to_string()))?;
            if total <= 1 || after == before.1.unwrap() {
                return Err(Failure::assert(
                    "a11y-search",
                    format!("find-next did not advance the hit: total={total}, before={:?}, after={after}", before.1),
                ));
            }
            announce_req = Some(AnnounceReq::Match { pos: after, total });
        }
        Action::OpenAccessibilityInspector => {
            if owner.rt.state.tab().is_none_or(|t| t.doc.is_none()) {
                return Err(Failure::assert("a11y-inspector", "no document is open".to_string()));
            }
            owner.rt.update(|s, tx| accessibility::open(s, Pane::Findings, tx));
            settle(&mut owner.rt, silent);
            wait_cached(&mut owner.rt, silent)?;
            settle(&mut owner.rt, silent);
            if !owner.rt.state.edit.a11y.open {
                return Err(Failure::assert("a11y-inspector", "the accessibility inspector did not open".to_string()));
            }
            let report = accessibility::cached_report(&owner.rt.state)
                .cloned()
                .ok_or_else(|| Failure::assert("a11y-inspector", "no cached standards report".to_string()))?;
            let mut saw_row = false;
            let mut expand: Option<(String, bool)> = None;
            let max_y = owner
                .rt
                .scroll_max_f64("a11y-findings-body")
                .map(|(_, y)| y as f32)
                .unwrap_or(0.0);
            let mut positions = vec![0.0f32];
            if max_y > 1.0 {
                positions.push(max_y * 0.5);
                positions.push(max_y);
            }
            for pos in positions {
                owner.rt.update(|_, tx| tx.scroll_to_instant("a11y-findings-body", 0.0, pos));
                settle(&mut owner.rt, silent);
                let elems = owner.rt.elements();
                for check in &report.checks {
                    let key = format!("a11y-check-{}", check.id);
                    let Some(el) = elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some(&key)) else {
                        continue;
                    };
                    saw_row = true;
                    let name = el.accessible_name.as_deref().or(el.label.as_deref()).unwrap_or("");
                    if !name.contains(status_label(check.status)) {
                        return Err(Failure::assert(
                            "a11y-check-row-status",
                            format!("check row {key} name {name:?} lacks status {:?}", status_label(check.status)),
                        ));
                    }
                    if !check.instances.is_empty() {
                        if el.role != "button" || !el.focusable {
                            return Err(Failure::assert(
                                "a11y-check-row-focus",
                                format!(
                                    "expandable check row {key} role={:?} focusable={}, expected button/focusable",
                                    el.role, el.focusable
                                ),
                            ));
                        }
                        if expand.is_none()
                            && let Some(before) = el.expanded
                        {
                            expand = Some((key.clone(), before));
                        }
                    }
                }
                if expand.is_some() {
                    break;
                }
            }
            if !saw_row {
                return Err(Failure::assert("a11y-check-row", "accessibility inspector exposed no check rows".to_string()));
            }
            if let Some((key, before_expanded)) = expand {
                owner.rt.update(|_, tx| tx.focus(&key, false));
                settle(&mut owner.rt, silent);
                let el = element_by_key(&owner.rt, &key)
                    .ok_or_else(|| Failure::assert("a11y-check-row", format!("check row {key} vanished")))?;
                if !el.focused {
                    return Err(Failure::assert("a11y-check-row-focus", format!("check row {key} did not take focus")));
                }
                owner.rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
                settle(&mut owner.rt, silent);
                let el = element_by_key(&owner.rt, &key)
                    .ok_or_else(|| Failure::assert("a11y-check-row", format!("check row {key} vanished")))?;
                if el.expanded != Some(!before_expanded) {
                    return Err(Failure::assert(
                        "a11y-check-row-expanded",
                        format!(
                            "Space on focused check row {key} left expanded={:?}, expected Some({})",
                            el.expanded,
                            !before_expanded
                        ),
                    ));
                }
            }
        }
        Action::ApplyAutoRepair => {
            if !owner.rt.state.edit.a11y.open {
                return Err(Failure::assert("a11y-repair", "accessibility inspector is not open".to_string()));
            }
            let before_report = accessibility::cached_report(&owner.rt.state)
                .cloned()
                .ok_or_else(|| Failure::assert("a11y-repair", "no cached report before repair".to_string()))?;
            let before_fails = before_report.fail_count;
            if owner.rt.state.tab().is_none_or(|t| t.doc.is_none()) {
                return Err(Failure::assert("a11y-repair", "no document is open".to_string()));
            }
            if owner.rt.state.edit.a11y.pane != Pane::Repair {
                if owner.rt.try_click_by_role("radio", "Repair").is_err() {
                    owner
                        .rt
                        .try_click("segment1")
                        .map_err(|e| Failure::assert("a11y-repair", format!("Repair segment: {e}")))?;
                }
                settle(&mut owner.rt, silent);
            }
            if owner.rt.state.edit.a11y.pane != Pane::Repair {
                return Err(Failure::assert(
                    "a11y-repair",
                    format!("pane is {:?}, expected Repair", owner.rt.state.edit.a11y.pane),
                ));
            }
            if owner.rt.find("a11y-apply").is_none() {
                return Err(Failure::assert("a11y-repair", "Apply button is missing in the Repair pane".to_string()));
            }
            owner
                .rt
                .try_click("a11y-apply")
                .map_err(|e| Failure::assert("a11y-repair", format!("a11y-apply: {e}")))?;
            settle(&mut owner.rt, silent);
            wait_repair_done(&mut owner.rt, silent)?;
            settle(&mut owner.rt, silent);
            let after_report = accessibility::cached_report(&owner.rt.state)
                .cloned()
                .ok_or_else(|| Failure::assert("a11y-repair", "no cached report after repair".to_string()))?;
            let st = &owner.rt.state.edit.a11y;
            if st.fixed_ids.is_empty() {
                return Err(Failure::assert("a11y-repair", "no Findings check flipped from Fail to Pass".to_string()));
            }
            if st.before_fails != Some(before_fails) {
                return Err(Failure::assert(
                    "a11y-repair",
                    format!("before_fails={:?}, expected Some({before_fails})", st.before_fails),
                ));
            }
            if after_report.fail_count >= before_fails {
                return Err(Failure::assert(
                    "a11y-repair",
                    format!("fail count did not drop: {before_fails} -> {}", after_report.fail_count),
                ));
            }
            let fixed_ids = st.fixed_ids.len();
            let mut flipped = false;
            for id in &st.fixed_ids {
                if before_report.checks.iter().any(|c| &c.id == id && c.status != reader_ops::inspect::CheckStatus::Pass)
                    && after_report
                        .checks
                        .iter()
                        .any(|c| &c.id == id && c.status == reader_ops::inspect::CheckStatus::Pass)
                {
                    flipped = true;
                    break;
                }
            }
            if !flipped {
                return Err(Failure::assert("a11y-repair", "fixed check ids did not flip to Pass in the rechecked report".to_string()));
            }
            let fixed = fixed_ids.max(before_fails.saturating_sub(after_report.fail_count));
            let expected = if after_report.fail_count == 0 {
                format!("Fixed all {fixed} failing checks.")
            } else {
                let effective_before = before_fails.max(fixed + after_report.fail_count);
                format!(
                    "Fixed {fixed} of {effective_before} failing checks. {} still fail.",
                    after_report.fail_count
                )
            };
            owner.untagged_dirty = true;
            announce_req = Some(AnnounceReq::Repair { expected });
        }
    }
    let anns = owner.rt.take_announcements();
    let anns = if silent { Vec::new() } else { anns };
    if let Some(req) = &announce_req {
        check_announcement(&anns, req)?;
    }
    validate_active(&owner.rt)?;
    Ok(snap_of(&owner.rt, &anns))
}

// ---- Tear test ---------------------------------------------------------------------------------

pub(super) struct A11y;

struct A11yHost;

impl Host for A11yHost {
    type App = A11yApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<A11yApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        A11yApp::start(dir, ctx.bug.clone())
    }

    fn act(&self, app: &mut A11yApp, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let bug = ctx.bug.clone();
        let silent = bug.as_deref() == Some(BUG_SILENT_ANNOUNCE);
        app.run(move |owner| apply(owner, action, silent))
    }

    fn observe(&self, app: &A11yApp, _ctx: &HostCtx) -> Option<Snap> {
        Some(app.last.clone())
    }
}

impl Test for A11y {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Accessibility of the desktop app: tagged and untagged PDF page semantics (roles, labels, bounds, screen-reader overlay gating and cap), accessible and pointer link activation, polite page/zoom/search/repair announcements, reduced motion, increased contrast, text scale, command palette shortcuts and accessibility inspector check rows with auto-repair".into(),
            ),
            max_steps: Some(18),
            bug: Some(BUG_DROP_PAGE_NODES.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, A11yHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let snap = snapshot(w);
        let mut c = Vec::new();
        if m.palette_open {
            c.push(Choice::exact(Action::CloseOverlay).weight(8));
            return c;
        }
        if m.inspector_open {
            if m.doc == Some(DocKind::Untagged)
                && !m.repair_applied
                && snap.as_ref().and_then(|s| s.report_fails).is_some_and(|n| n > 0)
            {
                c.push(Choice::exact(Action::ApplyAutoRepair).weight(8));
            }
            c.push(Choice::exact(Action::CloseOverlay).weight(4));
            return c;
        }
        if m.doc != Some(DocKind::Tagged) {
            c.push(Choice::exact(Action::OpenTagged).weight(9));
        }
        if m.doc != Some(DocKind::Untagged) {
            c.push(Choice::exact(Action::OpenUntagged).weight(9));
        }
        c.push(Choice::exact(Action::ToggleScreenReader(!m.screen_reader)).weight(if m.screen_reader { 2 } else { 5 }));
        for (v, wt) in [(1.0f32, 1), (1.25, 2), (1.5, 2)] {
            if (m.text_scale - v).abs() > 0.01 {
                c.push(Choice::exact(Action::SetTextScale(v)).weight(wt));
            }
        }
        c.push(Choice::exact(Action::SetReducedMotion(!m.reduced_motion)).weight(2));
        c.push(Choice::exact(Action::SetIncreasedContrast(!m.increased_contrast)).weight(3));
        if m.doc.is_some() {
            c.push(Choice::exact(Action::OpenPalette).weight(2));
        }
        if let Some(kind) = m.doc {
            for page in 0..PAGES {
                c.push(Choice::exact(Action::GoToPage(page)).weight(2));
            }
            let on_first = snap.as_ref().is_some_and(|s| s.page == Some(0));
            if m.screen_reader && on_first {
                c.push(Choice::exact(Action::ActivateLinkViaA11y).weight(5));
                c.push(Choice::exact(Action::PointerClickPage).weight(4));
            }
            let queries: &[(&str, u32)] = match kind {
                DocKind::Tagged => &[("Report", 4), ("Quarterly", 2), ("zzzznomatch", 3)],
                DocKind::Untagged => &[("delta", 4), ("Alpha", 2), ("zzzznomatch", 3)],
            };
            for &(q, wt) in queries {
                if snap.as_ref().is_some_and(|s| s.search_open && s.search_query == q) {
                    continue;
                }
                c.push(Choice::exact(Action::Search { query: q.to_string() }).weight(wt));
            }
            if snap.as_ref().is_some_and(|s| s.search_total > 1 && s.search_current.is_some()) {
                c.push(Choice::exact(Action::NextMatch).weight(3));
            }
            for (z, wt) in [(0.75f32, 2), (1.0, 1), (1.5, 2)] {
                if (m.zoom - z).abs() > 0.01 {
                    c.push(Choice::exact(Action::SetZoom(z)).weight(wt));
                }
            }
            c.push(Choice::exact(Action::OpenAccessibilityInspector).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::OpenTagged => {
                m.doc = Some(DocKind::Tagged);
                m.zoom = 1.0;
                m.palette_open = false;
                m.inspector_open = false;
                m.repair_applied = false;
            }
            Action::OpenUntagged => {
                m.doc = Some(DocKind::Untagged);
                m.zoom = 1.0;
                m.palette_open = false;
                m.inspector_open = false;
                m.repair_applied = false;
            }
            Action::ToggleScreenReader(on) => m.screen_reader = *on,
            Action::SetZoom(z) => m.zoom = *z,
            Action::SetTextScale(s) => m.text_scale = *s,
            Action::SetReducedMotion(on) => m.reduced_motion = *on,
            Action::SetIncreasedContrast(on) => m.increased_contrast = *on,
            Action::OpenPalette => m.palette_open = true,
            Action::CloseOverlay => {
                m.palette_open = false;
                m.inspector_open = false;
            }
            Action::OpenAccessibilityInspector => m.inspector_open = true,
            Action::ApplyAutoRepair => m.repair_applied = true,
            _ => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let Some(snap) = snapshot(w) else {
            return Err(Failure::assert(HOST, "no snapshot"));
        };
        let m = &*w.state;
        let fail = |name: &str, what: String| Err(Failure::assert(name, format!("{what}; app={snap:?}; model={m:?}")));
        if snap.screen_reader != m.screen_reader {
            return fail("a11y-screen-reader", format!("screen_reader is {}, expected {}", snap.screen_reader, m.screen_reader));
        }
        if snap.doc != m.doc {
            return fail("a11y-doc", format!("active document is {:?}, expected {:?}", snap.doc, m.doc));
        }
        if (snap.zoom - m.zoom).abs() > 0.01 {
            return fail("a11y-zoom", format!("zoom is {}, expected {}", snap.zoom, m.zoom));
        }
        if (snap.text_scale - m.text_scale).abs() > 1e-3 {
            return fail("a11y-text-scale", format!("text scale is {}, expected {}", snap.text_scale, m.text_scale));
        }
        if snap.reduced_motion != m.reduced_motion {
            return fail(
                "a11y-reduced-motion",
                format!("reduced_motion is {}, expected {}", snap.reduced_motion, m.reduced_motion),
            );
        }
        if snap.increased_contrast != m.increased_contrast || snap.kit_increased_contrast != m.increased_contrast {
            return fail(
                "a11y-increased-contrast",
                format!(
                    "increased_contrast={} kit={} expected {}",
                    snap.increased_contrast, snap.kit_increased_contrast, m.increased_contrast
                ),
            );
        }
        if snap.palette_open != m.palette_open {
            return fail("a11y-palette", format!("palette_open is {}, expected {}", snap.palette_open, m.palette_open));
        }
        if snap.palette_open {
            if snap.palette_options == 0
                || snap.palette_shortcut_options == 0
                || (m.doc.is_some() && snap.palette_find_shortcut.as_deref().is_none_or(|s| s.trim().is_empty()))
            {
                return fail(
                    "a11y-palette-shortcut",
                    format!(
                        "palette options={} with shortcut={} cmd-find shortcut={:?}",
                        snap.palette_options, snap.palette_shortcut_options, snap.palette_find_shortcut
                    ),
                );
            }
        }
        if snap.inspector_open != m.inspector_open {
            return fail("a11y-inspector", format!("inspector_open is {}, expected {}", snap.inspector_open, m.inspector_open));
        }
        if snap.inspector_open && snap.inspector_pane.is_none() {
            return fail("a11y-inspector", "inspector pane is missing".to_string());
        }
        if snap.audit_issues != 0 {
            return fail("a11y-audit", format!("a11y_audit returned {} issues", snap.audit_issues));
        }
        let _ = (snap.a11y_active, snap.page, snap.page_count, snap.overlay_keys.len(), snap.search_open, snap.search_query.as_str(), snap.search_total, snap.search_current, snap.find_next, snap.report_fails, snap.apply_available, snap.repair_fixed_ids, snap.announcements.len());
        Ok(())
    }
}