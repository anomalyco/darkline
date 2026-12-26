//! Every tool where a person looks for it, and the start screen's `?tool=` addresses, through the
//! real window: random orders of addresses followed (known and unknown), PDFs and a file that isn't
//! one opened, Cancel and Esc on the start screen, Start tabs opened and tabs closed, All tools…
//! opened under ⋯ and its tools pressed, and tools pinned to the toolbar with Customize toolbar….
//! After every step: the tool asked for before a PDF was open ran once, on the PDF it waited for,
//! and nothing else opened a dialog; the start screen names the job exactly while one waits; the
//! panel lists each command that can run, whole and inside the window; and the toolbar's own tools
//! are the default ones and what was pinned, nothing more.
//!
//! --plant-bug keeps the tool waiting behind the start screen after Cancel, so it runs on the next
//! PDF. By --bug-name: `desktop-ui-tools-surface-bloat` puts All tools in the toolbar unasked.

use super::{Desktop, Rt, WINDOW, key, settle};
use crate::common;
use reader_desktop::edit::markup::Tool;
use reader_desktop::rune::{Key, Mods};
use reader_desktop::{commands, task, toolbox, tools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::mpsc::channel;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-tools-surface";
const BUG: &str = "desktop-ui-tools-surface-cancel-kept";
const BUG_BLOAT: &str = "desktop-ui-tools-surface-bloat";

/// Two pages with a form field and a comment, one plain page, and no PDF at all.
const FILES: [&str; 3] = ["form.pdf", "plain.pdf", "notes.pdf"];
const FORM: usize = 0;
const PLAIN: usize = 1;
const BROKEN: usize = 2;

/// Addresses followed: the site's, other tools', one from a newer or mistyped link.
const SLUGS: [&str; 14] = ["merge", "images-to-pdf", "split", "compress", "sign", "redact", "check-redaction", "edit", "pdf-to-word", "pdf-to-excel", "metadata", "flatten", "booklet", "unknown"];

/// What each command shows when it runs: a page tool's name, else words of the dialog's title.
/// Those that ask the system for a file (Insert, Extract, from images) or change the pages at once
/// are left to other suites.
const SHOWS: [(&str, &str); 22] = [
    ("split", "Split"),
    ("reduce", "Reduce file size"),
    ("sign", "signature"),
    ("redact", "tool: redact"),
    ("edit-text", "tool: edit-text"),
    ("find", "find bar"),
    ("export-word", "Export"),
    ("export-excel", "Export"),
    ("export-markdown", "Export"),
    ("export-images", "images"),
    ("remove-metadata", "Properties"),
    ("flatten-forms-and-markup", "Flatten"),
    ("make-booklet", "Arrange on sheets"),
    ("arrange-on-sheets", "Arrange on sheets"),
    ("encrypt", "Encrypt"),
    ("restrict-permissions", "Encrypt"),
    ("show-fonts", "Properties"),
    ("show-security", "Properties"),
    ("show-size-breakdown", "Reduce file size"),
    ("save-as-pdfa", "PDF/A"),
    ("convert-to-greyscale", "greyscale"),
    ("print-all-tabs", "Print all tabs"),
];

/// Tools pinned in the trials, one of them the panel's own button.
const PINS: [&str; 4] = ["make-booklet", "export-word", "show-fonts", toolbox::ID];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    /// The address `?tool=<slug>`, as a visit to it starts.
    Visit(usize),
    Open(usize),
    /// The start screen's Cancel, or Esc.
    Cancel { esc: bool },
    NewTab,
    /// The tab in view closed.
    Close,
    /// Two PDFs dropped on the start screen while Merge waits, and the dialog closed again.
    DropToMerge,
    /// All tools… opened from ⋯, then closed.
    Panel { narrow: bool },
    /// All tools…, and this one of `SHOWS` pressed in it.
    Press(usize),
    /// Customize toolbar…, this one of `PINS` added.
    Pin(usize),
    /// Customize toolbar…, Reset to default.
    Reset,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TabM {
    /// None: a Start tab.
    file: Option<usize>,
    /// The tool its file couldn't take.
    left: Option<usize>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    tabs: Vec<TabM>,
    active: usize,
    waiting: Option<usize>,
    pins: Vec<usize>,
    /// What the last step should have shown.
    shown: Option<Shown>,
    /// The last step opened the panel.
    panel: bool,
}

/// A step's outcome: a command's own surface, or the words that it can't.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Shown {
    Surface(String),
    CantUse,
}

impl Model {
    fn start_view(&self) -> bool {
        self.tabs.get(self.active).is_none_or(|t| t.file.is_none())
    }
    fn document(&self) -> Option<usize> {
        self.tabs.get(self.active).and_then(|t| t.file).filter(|f| *f != BROKEN)
    }
    fn names(&self) -> bool {
        self.start_view() && self.waiting.is_some()
    }
}

fn task_of(slug: usize) -> Option<&'static task::Task> {
    task::from_query(&format!("?view=desktop&tool={}", SLUGS[slug]))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    tabs: Vec<String>,
    active: usize,
    start: bool,
    /// The start screen's words for a waiting tool, and its Cancel.
    headline: Option<String>,
    cancel: bool,
    /// What the step left over the window before it was closed again.
    surface: Option<String>,
    error: Option<String>,
    /// Something still over the window after Esc.
    stuck: Option<String>,
    /// The toolbar's own tools: as listed, and as drawn.
    listed: Vec<String>,
    drawn: Vec<String>,
    panel: Option<PanelSnap>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PanelSnap {
    /// Commands that can run and aren't in it, and rows that shouldn't be.
    missing: Vec<String>,
    extra: Vec<String>,
    /// Rows out of the window or under another.
    off: Vec<String>,
    groups: usize,
}

/// What's over the window: the last dialog's name, else the page tool armed.
fn surface(rt: &Rt) -> Option<String> {
    let dialog = rt.elements().into_iter().filter(|e| !e.exiting && (e.role == "dialog" || e.role == "alertdialog")).filter_map(|e| e.label.clone()).next_back();
    dialog.or(match rt.state.edit.mk.tool {
        Tool::Redact => Some("tool: redact".into()),
        Tool::Text => Some("tool: edit-text".into()),
        _ if rt.state.search_open => Some("find bar".into()),
        _ => None,
    })
}

fn escape(rt: &mut Rt) {
    key(rt, Key::Escape, Mods::default());
    settle(rt);
}

fn click(rt: &mut Rt, k: &str) -> Result<(), String> {
    rt.try_click(k).map_err(|e| format!("{k}: {e}"))?;
    settle(rt);
    Ok(())
}

fn open_panel(rt: &mut Rt) -> Result<(), String> {
    click(rt, "more")?;
    click(rt, "more-all-tools")
}

fn panel_snap(rt: &mut Rt) -> PanelSnap {
    let want: Vec<String> = toolbox::GROUPS.iter().flat_map(|g| g.tools).filter(|id| commands::by_id(id).is_some_and(|c| c.is_enabled(&rt.state))).map(|id| id.to_string()).collect();
    let rows: Vec<(String, [f32; 4])> = rt.elements().iter().filter(|e| !e.exiting).filter_map(|e| Some((e.key.as_deref()?.strip_prefix("all-tools-").filter(|id| commands::by_id(id).is_some())?.to_string(), e.rect))).collect();
    let (w, _) = rt.viewport();
    let mut off = Vec::new();
    for (i, (id, r)) in rows.iter().enumerate() {
        // A low window scrolls the panel; it never reaches past the sides.
        if r[0] < -0.5 || r[0] + r[2] > w + 0.5 || r[2] < 120.0 {
            off.push(format!("{id} at {r:?} in a window {w} wide"));
        }
        for (other, o) in &rows[..i] {
            if (r[0] + r[2]).min(o[0] + o[2]) - r[0].max(o[0]) > 0.5 && (r[1] + r[3]).min(o[1] + o[3]) - r[1].max(o[1]) > 0.5 {
                off.push(format!("{id} over {other}"));
            }
        }
    }
    let has = |id: &str| rows.iter().any(|(r, _)| r == id);
    PanelSnap {
        missing: want.iter().filter(|id| !has(id)).cloned().collect(),
        extra: rows.iter().map(|(id, _)| id).filter(|id| !want.contains(id)).cloned().collect(),
        off,
        groups: toolbox::GROUPS.iter().filter(|g| rt.presented(g.id).is_some()).count(),
    }
}

fn apply(rt: &mut Rt, action: &Action, bug: Option<&str>, dir: &Path) -> Result<Snap, String> {
    let mut panel = None;
    match action {
        Action::Visit(slug) => {
            // As a launch reads its address (`task::launch`): one it doesn't know changes nothing.
            if let Some(t) = task_of(*slug) {
                task::arm(&mut rt.state, t);
            }
        }
        Action::Open(i) => rt.state.open_path(dir.join(FILES[*i])),
        Action::Cancel { esc } => {
            let waiting = rt.state.start.task;
            if *esc { escape(rt) } else { click(rt, "task-cancel")? }
            if bug == Some(BUG) {
                rt.state.start.task = waiting;
            }
        }
        Action::NewTab => rt.state.new_start_tab(None),
        Action::Close => {
            let i = rt.state.active;
            rt.state.close_tab(i);
        }
        Action::DropToMerge => {
            if !task::dropped(&mut rt.state, &[dir.join(FILES[FORM]), dir.join(FILES[PLAIN])]) {
                return Err("Merge didn't take the PDFs dropped on it".into());
            }
        }
        Action::Panel { narrow } => {
            if *narrow {
                rt.set_viewport((560.0, 480.0), 1.0);
                settle(rt);
            }
            open_panel(rt)?;
            panel = Some(panel_snap(rt));
            escape(rt);
            if rt.presented("all-tools-scroll").is_some() && rt.state.custom.menu.is_some() {
                return Err("Esc didn't close All tools".into());
            }
            rt.set_viewport(WINDOW, 1.0);
        }
        Action::Press(i) => {
            open_panel(rt)?;
            click(rt, &format!("all-tools-{}", SHOWS[*i].0))?;
            if rt.state.custom.menu.is_some() {
                return Err(format!("All tools stayed open over {}", SHOWS[*i].0));
            }
        }
        Action::Pin(i) => {
            rt.update(|s, _| tools::customize(s));
            settle(rt);
            click(rt, &format!("grid-{}", PINS[*i]))?;
            click(rt, "tools-done")?;
        }
        Action::Reset => {
            rt.update(|s, _| tools::customize(s));
            settle(rt);
            click(rt, "tools-reset")?;
            click(rt, "tools-done")?;
        }
    }
    settle(rt);
    let mut snap = snap(rt, bug);
    snap.panel = panel;
    // What the step opened goes again, so the next one starts from the window.
    for _ in 0..3 {
        if surface(rt).is_none() {
            break;
        }
        escape(rt);
    }
    rt.state.edit.error = None;
    settle(rt);
    snap.stuck = surface(rt);
    Ok(snap)
}

fn snap(rt: &Rt, bug: Option<&str>) -> Snap {
    let s = &rt.state;
    let mut listed: Vec<String> = s.tool_ids.clone().unwrap_or_else(|| tools::DEFAULT.iter().map(|t| t.to_string()).collect());
    if bug == Some(BUG_BLOAT) && s.tab().is_some_and(|t| t.doc.is_some()) {
        listed.push(toolbox::ID.into());
    }
    let words = |k: &str| rt.elements().iter().find(|e| !e.exiting && e.key.as_deref() == Some(k)).map(|e| e.label.clone().or(e.text.clone()).unwrap_or_default());
    let known: Vec<&str> = tools::all_tools().filter_map(|c| c.tool.map(|(id, _)| id)).collect();
    Snap {
        tabs: s.tabs.iter().map(|t| if t.start { "start".into() } else { t.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }).collect(),
        active: s.active,
        start: s.tabs.is_empty() || s.start_active(),
        headline: words("start-headline"),
        cancel: rt.presented("task-cancel").is_some(),
        surface: surface(rt),
        error: s.edit.error.clone(),
        stuck: None,
        drawn: rt.elements().iter().filter(|e| !e.exiting).filter_map(|e| e.key.as_deref()?.strip_prefix("tool-").filter(|id| known.contains(id)).map(String::from)).collect(),
        listed,
        panel: None,
    }
}

/// The settings are the process's: the toolbar goes back to its own before and after a trial.
pub(super) struct ToolsApp(Option<Desktop>);

impl Drop for ToolsApp {
    fn drop(&mut self) {
        drop(self.0.take());
        reader_desktop::config::set("toolbar.tools", None::<bool>);
    }
}

pub(super) struct ToolsHost;

impl ToolsHost {
    fn run(app: &ToolsApp, f: impl FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static) -> Result<Snap, Failure> {
        let (tx, rx) = channel();
        let desktop = app.0.as_ref().ok_or_else(|| Failure::assert(HOST, "no app"))?;
        desktop
            .run(move |rt| {
                let _ = tx.send(f(rt)?);
                Ok(super::Snap::default())
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        rx.recv().map_err(|_| Failure::assert(HOST, "no snapshot"))
    }
}

impl Host for ToolsHost {
    type App = ToolsApp;
    type Action = Action;
    type Reply = ();
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<ToolsApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let form = common::pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /DA (/Helv 12 Tf 0 g) >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 600] /Annots [5 0 R 6 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 600] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ada) /Rect [40 500 240 530] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>".into(),
            "<< /Type /Annot /Subtype /Square /Rect [40 300 140 360] /C [1 0 0] /P 3 0 R /F 4 >>".into(),
        ]);
        for (name, bytes) in FILES.iter().zip([form, common::pages_by_width(&[400]), b"just notes, not a PDF".to_vec()]) {
            std::fs::write(dir.join(name), bytes).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        }
        reader_desktop::config::set("toolbar.tools", None::<bool>);
        let app = ToolsApp(Some(Desktop::start(dir)?));
        Self::run(&app, |rt| {
            rt.state.tabs.clear();
            rt.state.tool_ids = None;
            settle(rt);
            Ok(Snap::default())
        })?;
        Ok(app)
    }

    fn act(&self, app: &mut ToolsApp, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let dir = app.0.as_ref().map(|d| d.dir.clone()).unwrap_or_default();
        Self::run(app, move |rt| {
            let snap = apply(rt, &action, bug.as_deref(), &dir)?;
            LAST.with(|l| *l.borrow_mut() = Some(snap.clone()));
            Ok(snap)
        })
        .map(drop)
    }

    fn observe(&self, app: &ToolsApp, _ctx: &HostCtx) -> Option<Snap> {
        // As the last step left it: what it opened is closed by now.
        Self::run(app, |_| Ok(LAST.with(|l| l.borrow().clone()).unwrap_or_default())).ok()
    }
}

thread_local! {
    /// The last step's snapshot, on the app's own thread.
    static LAST: std::cell::RefCell<Option<Snap>> = const { std::cell::RefCell::new(None) };
}

pub(super) struct ToolsSurface;

/// The tool `slug` on `file`, open now: what it shows.
fn runs(slug: usize, file: usize) -> Option<Shown> {
    let task = task_of(slug)?;
    if file == PLAIN && matches!(task.command, "split" | "flatten-forms-and-markup") {
        return Some(Shown::CantUse);
    }
    Some(Shown::Surface(task.command.into()))
}

/// Opens `file` in the model, `slug` waiting for it.
fn open(m: &mut Model, file: usize) {
    let slug = if m.start_view() {
        m.waiting.take().filter(|s| task_of(*s).is_some_and(|t| t.on_document))
    } else {
        m.tabs[m.active].left.take()
    };
    let start = m.tabs.get(m.active).is_some_and(|t| t.file.is_none());
    if let Some(j) = m.tabs.iter().position(|t| t.file == Some(file)) {
        let from = m.active;
        m.active = j;
        if start {
            m.tabs.remove(from);
            m.active -= usize::from(from < j);
        }
    } else if start {
        m.tabs[m.active] = TabM { file: Some(file), left: None };
    } else {
        m.tabs.push(TabM { file: Some(file), left: None });
        m.active = m.tabs.len() - 1;
    }
    match slug {
        Some(s) if file == BROKEN => m.tabs[m.active].left = Some(s),
        Some(s) => m.shown = runs(s, file),
        None => {}
    }
}

impl Test for ToolsSurface {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Every tool is listed under All tools and runs from it; a tool asked for by address waits on the start screen, runs once on the PDF opened there, and not when cancelled; the toolbar keeps to its default tools and the ones pinned".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ToolsHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut out: Vec<Choice<Action>> = (0..SLUGS.len()).map(|i| Choice::exact(Action::Visit(i))).collect();
        for i in 0..FILES.len() {
            out.push(Choice::exact(Action::Open(i)).weight(4));
        }
        out.push(Choice::exact(Action::NewTab).weight(2));
        if !m.tabs.is_empty() {
            out.push(Choice::exact(Action::Close).weight(4));
        }
        if m.names() {
            for esc in [false, true] {
                out.push(Choice::exact(Action::Cancel { esc }).weight(4));
            }
            if m.waiting.is_some_and(|s| SLUGS[s] == "merge") {
                out.push(Choice::exact(Action::DropToMerge).weight(6));
            }
        }
        if let Some(file) = m.document() {
            for narrow in [false, true] {
                out.push(Choice::exact(Action::Panel { narrow }).weight(2));
            }
            for (i, (id, _)) in SHOWS.iter().enumerate() {
                // Not one that can't run on it: that isn't in the panel. Sign and Edit text are the
                // toolbar's, and Properties' titles are checked on the form.
                let listed = toolbox::GROUPS.iter().any(|g| g.tools.contains(id));
                if listed && (file == FORM || !matches!(*id, "split" | "flatten-forms-and-markup" | "remove-metadata" | "show-fonts" | "show-security")) {
                    out.push(Choice::exact(Action::Press(i)));
                }
            }
            for i in (0..PINS.len()).filter(|i| !m.pins.contains(i)) {
                out.push(Choice::exact(Action::Pin(i)).weight(2));
            }
            if !m.pins.is_empty() {
                out.push(Choice::exact(Action::Reset).weight(2));
            }
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        (m.shown, m.panel) = (None, false);
        match &action {
            Action::Visit(slug) => {
                if task_of(*slug).is_some() {
                    if !m.start_view() {
                        new_tab(m);
                    }
                    m.waiting = Some(*slug);
                }
            }
            Action::Open(i) => open(m, *i),
            Action::Cancel { .. } => m.waiting = None,
            Action::NewTab => new_tab(m),
            Action::Close => {
                let tab = m.tabs.remove(m.active);
                m.active = m.active.min(m.tabs.len().saturating_sub(1));
                if tab.file.is_none() {
                    m.waiting = None;
                } else if m.tabs.is_empty() {
                    m.waiting = tab.left;
                }
            }
            Action::DropToMerge => m.shown = Some(Shown::Surface("merge-pdfs".into())),
            Action::Panel { .. } => m.panel = true,
            Action::Press(i) => m.shown = Some(Shown::Surface(SHOWS[*i].0.into())),
            Action::Pin(i) => m.pins.push(*i),
            Action::Reset => m.pins.clear(),
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let Some(snap) = w.snapshot(HOST).filter(|v| !v.is_null()) else { return Ok(()) };
        let snap: Snap = serde_json::from_value(Value::clone(snap)).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        if snap.listed.is_empty() {
            return Ok(());
        }
        let m = &*w.state;
        let fail = |name: &str, what: String| Err(Failure::assert(name, format!("{what}; app: {snap:?}")));
        let tabs: Vec<String> = m.tabs.iter().map(|t| t.file.map_or("start", |f| FILES[f]).to_string()).collect();
        if snap.tabs != tabs || (!tabs.is_empty() && snap.active != m.active) {
            return fail("tabs", format!("the tabs should be {tabs:?} with {} in view", m.active));
        }
        if snap.start != m.start_view() || snap.cancel != m.names() {
            return fail("start", format!("the start screen in view should be {} and naming a job {}", m.start_view(), m.names()));
        }
        // The headline's own words, from the task that waits (the plain start screen says Open a PDF
        // or shows the recent files).
        if let Some(t) = m.waiting.filter(|_| m.start_view()).and_then(task_of)
            && snap.headline.as_deref() != Some((t.headline)())
        {
            return fail("headline", format!("the start screen should say {:?}", (t.headline)()));
        }
        match &m.shown {
            None if snap.surface.is_some() => return fail("uninvited", "nothing should have opened over the window".into()),
            None if snap.error.is_some() => return fail("uninvited", "nothing should have failed".into()),
            None => {}
            Some(Shown::CantUse) => {
                if snap.surface.is_some() || snap.error.is_none() {
                    return fail("cant-use", "a tool with nothing to do here should say so and open nothing".into());
                }
            }
            Some(Shown::Surface(id)) => {
                let words = SHOWS.iter().find(|(c, _)| c == id).map_or("Merge", |(_, w)| w);
                if !snap.surface.as_ref().is_some_and(|s| s.contains(words)) {
                    return fail("runs", format!("{id} should have opened ({words:?})"));
                }
            }
        }
        if snap.stuck.is_some() {
            return fail("stuck", "Esc should close what a tool opened".into());
        }
        let own: Vec<&str> = tools::DEFAULT.iter().copied().chain(m.pins.iter().map(|i| PINS[*i])).collect();
        if snap.listed != own || snap.drawn.iter().any(|id| !own.contains(&id.as_str())) {
            return fail("toolbar", format!("the toolbar's tools should be {own:?}"));
        }
        if let Some(p) = &snap.panel
            && (!p.missing.is_empty() || !p.extra.is_empty() || !p.off.is_empty() || p.groups != toolbox::GROUPS.len())
        {
            return fail("panel", "All tools should list every tool that can run now, each in its place".into());
        }
        if m.panel != snap.panel.is_some() {
            return fail("panel", "All tools should have opened".into());
        }
        Ok(())
    }
}

/// ⌘T, or an address followed over a document: the one Start tab, in front.
fn new_tab(m: &mut Model) {
    match m.tabs.iter().position(|t| t.file.is_none()) {
        Some(i) => m.active = i,
        None => {
            m.tabs.push(TabM { file: None, left: None });
            m.active = m.tabs.len() - 1;
            m.waiting = None;
        }
    }
}
