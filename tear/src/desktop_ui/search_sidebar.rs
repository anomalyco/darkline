//! The Search sidebar panel through the real desktop app on Rune's headless Runtime: two small
//! multi-page fixtures are searched with mixed-case words, prefixes, repeated hits on one page,
//! a custom page label, a zero-match query and a regular expression; results are clicked,
//! stepped and toggled across tabs, Find bar open/close, text scale and increased contrast. The
//! sidebar's field, its match count, the virtualized result rows, their cached snippets and
//! highlights, the selected row's accessibility state, the viewer's jump and the structural
//! accessibility audit are checked after every step.
//!
//! --plant-bug (desktop-ui-search-sidebar-click-noop) restores the previous hit and scroll
//! after clicking a result row, so the click appears to do nothing. By --bug-name,
//! desktop-ui-search-sidebar-drop-snippets hides the cached snippets of mounted result rows.

use super::FRAME;
use crate::common;
use reader_core::{Query, SearchOptions};
use reader_desktop::app::App;
use reader_desktop::rune::{ElementInfo, Env, Runtime, TextEdit};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-search-sidebar";
const BUG_CLICK_NOOP: &str = "desktop-ui-search-sidebar-click-noop";
const BUG_DROP_SNIPPETS: &str = "desktop-ui-search-sidebar-drop-snippets";
const MAX_STEPS: u32 = 14;
const WINDOW: (f32, f32) = (1180.0, 860.0);
const NAMES: [&str; 2] = ["a.pdf", "b.pdf"];
const PAGES: [usize; 2] = [4, 3];
const QUERIES: [&str; 5] = ["alpha", "Alpha", "signal", "zzzznomatch", "alp[ha]+"];
const MAX_CACHED_PAGES: usize = 64;

type Rt = Runtime<App>;

// ---- Fixtures ----------------------------------------------------------------------------------

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// Four pages: mixed case, a prefix, repeated hits on a page, a custom roman page label on the
/// first page and a word absent everywhere.
fn fixture_a() -> Vec<u8> {
    let texts = [
        "Alpha alpha alphabet omega",
        "alpha alpha alpha beta",
        "alphabet Alpha alpha",
        "gamma alpha",
    ];
    let page = |contents: usize| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 11 0 R >> >> /Contents {contents} 0 R >>"
        )
    };
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /r >>] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>".to_string(),
        page(7),
        page(8),
        page(9),
        page(10),
    ];
    for t in texts {
        objs.push(stream(&format!("BT /F1 18 Tf 72 700 Td ({t}) Tj ET")));
    }
    objs.push(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_string(),
    );
    common::pdf(&objs)
}

/// Three pages with their own words: "Signal", "signal", "signaling" on page 1, one "alpha" on
/// page 3.
fn fixture_b() -> Vec<u8> {
    let texts = ["Signal signal signaling", "beta gamma", "alpha only here"];
    let page = |contents: usize| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 9 0 R >> >> /Contents {contents} 0 R >>"
        )
    };
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string(),
        page(6),
        page(7),
        page(8),
    ];
    for t in texts {
        objs.push(stream(&format!("BT /F1 18 Tf 72 700 Td ({t}) Tj ET")));
    }
    objs.push(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_string(),
    );
    common::pdf(&objs)
}

// ---- Actions and model -------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    OpenA,
    OpenB,
    SwitchTab,
    CloseActiveTab,
    OpenSidebar,
    ToggleFromFind,
    CloseFindBar,
    Search(String),
    ClearSearch,
    ToggleCase,
    ToggleWord,
    ToggleRegex,
    ClickResult { page: usize, k: usize },
    NextMatch,
    PrevMatch,
    SetTextScale(u32),
    SetContrast(bool),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TabModel {
    fixture: u8,
    query: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    tabs: Vec<TabModel>,
    active: usize,
    sidebar_open: bool,
    last_click: Option<(usize, usize)>,
    expect_current: Option<(usize, usize)>,
    text_scale: f32,
    contrast: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            sidebar_open: false,
            last_click: None,
            expect_current: None,
            text_scale: 1.0,
            contrast: false,
        }
    }
}

impl Model {
    fn active_tab(&self) -> Option<&TabModel> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut TabModel> {
        self.tabs.get_mut(self.active)
    }
}

// ---- Snapshot ----------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct OptionsSnap {
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SnippetSnap {
    text: String,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct RowSnap {
    page: usize,
    k: usize,
    selected_app: bool,
    selected_a11y: bool,
    snippet: Option<SnippetSnap>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Snap {
    tabs: usize,
    active: usize,
    active_name: String,
    page_count: usize,
    query: String,
    options: OptionsSnap,
    search_edit: String,
    done: bool,
    next_pending: bool,
    error: Option<String>,
    total: usize,
    doc_total: Option<usize>,
    pages: Vec<(usize, usize)>,
    current: Option<(usize, usize)>,
    position: Option<usize>,
    view_page: usize,
    hit_in_viewport: bool,
    sidebar_visible: bool,
    find_open: bool,
    find_show_all: bool,
    find_close: bool,
    panel_mounted: bool,
    panel_fits: bool,
    panel_detail: String,
    results_mounted: bool,
    rows: Vec<RowSnap>,
    cached_pages: usize,
    current_row_mounted: bool,
    audit: Vec<String>,
    text_scale: f32,
    contrast: bool,
}

fn parse_row_key(key: &str) -> Option<(usize, usize)> {
    let mut it = key.strip_prefix("sr-")?.split('-');
    let page = it.next()?.parse::<usize>().ok()?;
    let k = it.next()?.parse::<usize>().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((page, k))
}

fn mounted_rows(rt: &Rt) -> Vec<(usize, usize)> {
    let mut found = std::collections::BTreeSet::new();
    for e in rt.elements() {
        if e.exiting {
            continue;
        }
        if let Some(k) = e.key.as_deref()
            && let Some(row) = parse_row_key(k)
        {
            found.insert(row);
        }
    }
    found.into_iter().collect()
}

fn panel_state(elements: &[ElementInfo]) -> (bool, bool, String) {
    let Some(panel) = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("search-panel"))
    else {
        return (false, false, "search-panel not mounted".to_string());
    };
    let parent = elements
        .iter()
        .filter(|e| {
            !e.exiting
                && e.key.as_deref() == Some("sidebar")
                && panel.path.len() > e.path.len()
                && panel.path.starts_with(e.path.as_str())
                && panel.path.as_bytes().get(e.path.len()) == Some(&b'/')
        })
        .max_by_key(|e| e.path.len());
    let Some(side) = parent else {
        return (
            true,
            false,
            format!("no sidebar ancestor for {}", panel.path),
        );
    };
    let left = side.rect[0];
    let right = left + side.rect[2];
    let mut fit = panel.rect[2] > 0.0
        && panel.rect[0] >= left - 0.5
        && panel.rect[0] + panel.rect[2] <= right + 0.5;
    let mut detail = format!("panel {:?} sidebar {:?}", panel.rect, side.rect);
    if fit {
        for e in elements {
            if e.exiting {
                continue;
            }
            let Some(key) = e.key.as_deref() else {
                continue;
            };
            if !(key.starts_with("search-") || key.starts_with("sr-")) {
                continue;
            }
            let inside = e.path == panel.path
                || (e.path.starts_with(panel.path.as_str())
                    && e.path.as_bytes().get(panel.path.len()) == Some(&b'/'));
            if !inside || e.rect[2] <= 0.0 {
                continue;
            }
            if e.rect[0] < left - 0.5 || e.rect[0] + e.rect[2] > right + 0.5 {
                fit = false;
                detail = format!(
                    "{key} rect {:?} overflows sidebar x {left}..{right}",
                    e.rect
                );
                break;
            }
        }
    }
    (true, fit, detail)
}

fn snap_of(rt: &Rt, bug: Option<&str>) -> Result<Snap, String> {
    let s = &rt.state;
    let tab = s.tab();
    let elements = rt.elements();
    let tree = rt.accessibility_tree();
    let sidebar_visible = reader_desktop::search_sidebar::visible(s);

    let (query, opts_raw) = tab.map_or((String::new(), SearchOptions::default()), |t| {
        (t.search.query.clone(), t.search.options)
    });
    let options = OptionsSnap {
        case_sensitive: opts_raw.case_sensitive,
        whole_word: opts_raw.whole_word,
        regex: opts_raw.regex,
    };

    let doc_total = match (tab.and_then(|t| t.doc.as_ref()), query.trim().is_empty()) {
        (None, _) => None,
        (Some(_), true) => Some(0),
        (Some(doc), false) => match Query::new(&query, opts_raw) {
            Ok(q) => {
                let mut total = 0usize;
                let mut ok = true;
                for page in 0..doc.page_count() {
                    match doc.find_on_page(page, &q, usize::MAX) {
                        Ok((n, _)) => total += n,
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                ok.then_some(total)
            }
            Err(_) => None,
        },
    };

    let pages: Vec<(usize, usize)> = tab
        .map(|t| t.search.pages.iter().map(|(p, n)| (*p, *n)).collect())
        .unwrap_or_default();
    let current = tab.and_then(|t| t.search.current);
    let position = tab.and_then(|t| t.search.position());
    let view_page = tab.map_or(0, |t| t.view.current_page(s.viewport));
    let hit_in_viewport = tab
        .and_then(|t| {
            let (p, k) = t.search.current?;
            let hit = t.search.resolved.get(&p)?.get(k)?;
            let rect = hit.rects.first()?;
            let page_top = *t.view.layout.tops.get(p)?;
            let page_left = *t.view.layout.lefts.get(p)?;
            let zoom = t.view.layout.zoom;
            let x0 = page_left + rect.x0 * zoom;
            let x1 = page_left + rect.x1 * zoom;
            let y0 = page_top + rect.y0 * zoom;
            let y1 = page_top + rect.y1 * zoom;
            let sx = t.view.scroll[0];
            let sy = t.view.scroll[1];
            Some(x0 >= sx && x1 <= sx + s.viewport[0] && y0 >= sy && y1 <= sy + s.viewport[1])
        })
        .unwrap_or(false);

    let selected_a11y: Vec<String> = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| {
            let id = n.author_id()?;
            (id.starts_with("sr-") && n.is_selected() == Some(true) && n.aria_current() == Some(reader_desktop::rune::rune_a11y::AriaCurrent::Location)).then_some(id.to_string())
        })
        .collect();

    let mut row_map: std::collections::BTreeMap<(usize, usize), String> =
        std::collections::BTreeMap::new();
    for e in &elements {
        if e.exiting {
            continue;
        }
        if let Some(key) = e.key.as_deref()
            && let Some(row) = parse_row_key(key)
        {
            row_map.entry(row).or_insert_with(|| key.to_string());
        }
    }
    let mut rows = Vec::with_capacity(row_map.len());
    for ((page, k), key) in &row_map {
        let selected_app = current == Some((*page, *k));
        let selected_a11y_row = selected_a11y.iter().any(|id| id == key);
        let snippet = if bug == Some(BUG_DROP_SNIPPETS) {
            None
        } else {
            tab.and_then(|t| {
                let doc = t.doc.as_ref()?;
                let sn = s.search_sidebar.snippet_for(
                    t.id,
                    doc.id(),
                    &t.search.query,
                    t.search.options,
                    *page,
                    *k,
                )?;
                Some(SnippetSnap {
                    text: sn.text.clone(),
                    start: sn.highlight.start,
                    end: sn.highlight.end,
                })
            })
        };
        rows.push(RowSnap {
            page: *page,
            k: *k,
            selected_app,
            selected_a11y: selected_a11y_row,
            snippet,
        });
    }
    let current_row_mounted = current.is_some_and(|c| row_map.contains_key(&c));

    let (panel_mounted, panel_fits, panel_detail) = panel_state(&elements);
    let results_mounted = elements
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some("search-results-list"));
    let find_open = s.search_open;
    let find_show_all = elements
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some("find-show-all"));
    let find_close = elements
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some("find-close"));

    let structural = [
        "unnamed-control",
        "focus-role-mismatch",
        "unnamed-image",
        "label-in-name-mismatch",
        "duplicate-sibling-name",
        "small-target",
    ];
    let mut audit = Vec::new();
    for issue in rt.a11y_audit() {
        let rule = issue.rule.as_str();
        let search_key = issue.key.as_deref().is_some_and(|k| {
            k.starts_with("search-") || k.starts_with("sr-") || k.starts_with("find-")
        });
        if structural.contains(&rule) || search_key {
            audit.push(format!(
                "{rule} key={:?} role={} detail={}",
                issue.key, issue.role, issue.detail
            ));
        }
    }

    Ok(Snap {
        tabs: s.tabs.len(),
        active: s.active,
        active_name: tab
            .and_then(|t| t.path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        page_count: tab
            .and_then(|t| t.doc.as_ref())
            .map_or(0, |d| d.page_count()),
        query,
        options,
        search_edit: s.search_edit.text.clone(),
        done: tab.is_some_and(|t| t.search.done),
        next_pending: tab.is_some_and(|t| t.search.next.is_some()),
        error: tab.and_then(|t| t.search.error.clone()),
        total: tab.map_or(0, |t| t.search.total()),
        doc_total,
        pages,
        current,
        position,
        view_page,
        hit_in_viewport,
        sidebar_visible,
        find_open,
        find_show_all,
        find_close,
        panel_mounted,
        panel_fits,
        panel_detail,
        results_mounted,
        rows,
        cached_pages: s.search_sidebar.cached_page_count(),
        current_row_mounted,
        audit,
        text_scale: rt.zoom(),
        contrast: reader_desktop::chrome::increased_contrast(),
    })
}

// ---- Host --------------------------------------------------------------------------------------

struct Owner {
    rt: Rt,
    paths: [PathBuf; 2],
    last: Snap,
}

type Job = Box<dyn FnOnce(&mut Owner) -> Result<Snap, Failure> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, Failure>>),
    Close(Sender<()>),
}

struct SearchSidebarApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SearchSidebarApp {
    fn start(dir: PathBuf, paths: [PathBuf; 2], bug: Option<String>) -> Result<Self, Failure> {
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, paths, bug, rx, ready))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        built
            .recv()
            .map_err(|_| Failure::assert(HOST, "the app's thread stopped while starting"))??;
        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    fn run<F>(&self, f: F) -> Result<Snap, Failure>
    where
        F: FnOnce(&mut Owner) -> Result<Snap, Failure> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx
            .send(Cmd::Run(Box::new(f), out))
            .map_err(|_| Failure::assert(HOST, "the app's thread is gone"))?;
        reply
            .recv()
            .map_err(|_| Failure::assert(HOST, "the app's thread stopped"))?
    }
}

impl Drop for SearchSidebarApp {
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

fn owner(
    dir: PathBuf,
    paths: [PathBuf; 2],
    bug: Option<String>,
    rx: Receiver<Cmd>,
    ready: Sender<Result<Snap, Failure>>,
) {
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
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.set_system_increased_contrast(false);
        rt.invalidate();
        for _ in 0..3 {
            pump(&mut rt);
        }
        let last = snap_of(&rt, bug.as_deref()).map_err(|e| Failure::assert(HOST, e))?;
        Ok::<_, Failure>(Owner { rt, paths, last })
    }));
    let owner = match built {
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
    let initial = owner.last.clone();
    if ready.send(Ok(initial)).is_err() {
        return;
    }
    let mut owner = owner;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut owner)))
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

fn pump(rt: &mut Rt) {
    rt.frame(FRAME);
    rt.settle_all();
}

fn search_settled(s: &App) -> bool {
    let Some(tab) = s.tab() else { return true };
    if tab.search.next.is_some() {
        return false;
    }
    if tab.search.error.is_some() || tab.search.query.trim().is_empty() {
        return true;
    }
    tab.search.done
}

fn ready_rows(rt: &Rt) -> bool {
    let s = &rt.state;
    if !reader_desktop::search_sidebar::visible(s) {
        return true;
    }
    let Some(tab) = s.tab() else { return true };
    if tab.search.total() == 0 {
        return true;
    }
    let rows = mounted_rows(rt);
    if rows.is_empty() {
        return false;
    }
    let Some(doc) = tab.doc.as_ref() else {
        return false;
    };
    for (page, k) in &rows {
        if s.search_sidebar
            .snippet_for(
                tab.id,
                doc.id(),
                &tab.search.query,
                tab.search.options,
                *page,
                *k,
            )
            .is_none()
        {
            return false;
        }
    }
    if let Some((p, k)) = tab.search.current
        && !rows.contains(&(p, k))
    {
        return false;
    }
    true
}

fn settle_wait(rt: &mut Rt) {
    rt.invalidate();
    for _ in 0..2 {
        pump(rt);
    }
    let start = Instant::now();
    loop {
        pump(rt);
        if search_settled(&rt.state) && ready_rows(rt) {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            break;
        }
        std::thread::yield_now();
        if start.elapsed() > Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    for _ in 0..3 {
        pump(rt);
    }
}

fn wait_open(rt: &mut Rt, pages: usize) -> Result<(), Failure> {
    rt.invalidate();
    let start = Instant::now();
    loop {
        pump(rt);
        if rt.state.tab().is_some_and(|t| {
            t.doc.as_ref().is_some_and(|d| d.page_count() == pages) && t.view.layout.len() == pages
        }) {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(3) {
            return Err(Failure::assert(
                HOST,
                format!(
                    "timed out opening the {pages}-page fixture (tabs={}, doc={:?}, layout={})",
                    rt.state.tabs.len(),
                    rt.state
                        .tab()
                        .and_then(|t| t.doc.as_ref().map(|d| d.page_count())),
                    rt.state.tab().map_or(0, |t| t.view.layout.len())
                ),
            ));
        }
        std::thread::yield_now();
        if start.elapsed() > Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn toggle_option(owner: &mut Owner, key: &str) -> Result<(), Failure> {
    if owner.rt.find(key).is_none() {
        return Err(Failure::assert(HOST, format!("{key} isn't mounted")));
    }
    owner
        .rt
        .try_click(key)
        .map_err(|e| Failure::assert(HOST, format!("click {key}: {e}")))?;
    settle_wait(&mut owner.rt);
    Ok(())
}

fn apply(owner: &mut Owner, action: Action, bug: Option<&str>) -> Result<Snap, Failure> {
    let _ = owner.rt.take_announcements();
    match action {
        Action::OpenA => {
            let path = owner.paths[0].clone();
            owner.rt.update(move |s, _| s.open_path(path));
            wait_open(&mut owner.rt, PAGES[0])?;
            settle_wait(&mut owner.rt);
        }
        Action::OpenB => {
            let path = owner.paths[1].clone();
            owner.rt.update(move |s, _| s.open_path(path));
            wait_open(&mut owner.rt, PAGES[1])?;
            settle_wait(&mut owner.rt);
        }
        Action::SwitchTab => {
            owner.rt.update(|s, _| {
                if s.tabs.len() == 2 {
                    let other = if s.active == 0 { 1 } else { 0 };
                    s.activate(other);
                }
            });
            settle_wait(&mut owner.rt);
        }
        Action::CloseActiveTab => {
            owner.rt.update(|s, _| {
                if s.tabs.len() == 2 {
                    s.close_tab(s.active);
                }
            });
            settle_wait(&mut owner.rt);
        }
        Action::OpenSidebar => {
            owner
                .rt
                .update(|s, tx| reader_desktop::search_sidebar::open(s, tx));
            settle_wait(&mut owner.rt);
        }
        Action::ToggleFromFind => {
            if !owner.rt.state.search_open {
                owner
                    .rt
                    .update(|s, tx| reader_desktop::commands::open_search(s, tx));
            } else if owner.rt.find("find-show-all").is_some() {
                owner
                    .rt
                    .try_click("find-show-all")
                    .map_err(|e| Failure::assert(HOST, format!("click find-show-all: {e}")))?;
            }
            settle_wait(&mut owner.rt);
        }
        Action::CloseFindBar => {
            if owner.rt.find("find-close").is_some() {
                owner
                    .rt
                    .try_click("find-close")
                    .map_err(|e| Failure::assert(HOST, format!("click find-close: {e}")))?;
            } else {
                owner
                    .rt
                    .update(|s, _| reader_desktop::commands::close_search(s));
            }
            settle_wait(&mut owner.rt);
        }
        Action::Search(q) => {
            let q = q.to_string();
            owner.rt.update(move |s, _| {
                s.search_edit = TextEdit::new(q.clone());
                reader_desktop::edit::replace::dismiss(s);
                s.start_search(q);
            });
            settle_wait(&mut owner.rt);
        }
        Action::ClearSearch => {
            if owner.rt.find("search-sidebar-clear").is_some() {
                owner.rt.try_click("search-sidebar-clear").map_err(|e| {
                    Failure::assert(HOST, format!("click search-sidebar-clear: {e}"))
                })?;
            } else {
                owner
                    .rt
                    .update(|s, _| reader_desktop::search_sidebar::clear(s));
            }
            settle_wait(&mut owner.rt);
        }
        Action::ToggleCase => toggle_option(owner, "search-opt-case")?,
        Action::ToggleWord => toggle_option(owner, "search-opt-word")?,
        Action::ToggleRegex => toggle_option(owner, "search-opt-regex")?,
        Action::ClickResult { page, k } => {
            let key = format!("sr-{page}-{k}");
            if owner.rt.find(&key).is_none() {
                return Err(Failure::assert(HOST, format!("{key} isn't mounted")));
            }
            let (prev_current, prev_scroll) = owner
                .rt
                .state
                .tab()
                .map_or((None, [0.0, 0.0]), |t| (t.search.current, t.view.scroll));
            owner
                .rt
                .try_click(&key)
                .map_err(|e| Failure::assert(HOST, format!("click {key}: {e}")))?;
            if bug == Some(BUG_CLICK_NOOP) && prev_current != Some((page, k)) {
                let (vp, scale) = (owner.rt.state.viewport, owner.rt.state.scale);
                if let Some(tab) = owner.rt.state.tab_mut() {
                    tab.search.current = prev_current;
                    tab.view.scroll = prev_scroll;
                    tab.view.apply_scroll(vp, scale);
                }
                owner.rt.invalidate();
            }
            settle_wait(&mut owner.rt);
        }
        Action::NextMatch => {
            owner.rt.update(|s, _| s.next_hit(true));
            settle_wait(&mut owner.rt);
        }
        Action::PrevMatch => {
            owner.rt.update(|s, _| s.next_hit(false));
            settle_wait(&mut owner.rt);
        }
        Action::SetTextScale(scale) => {
            let scale = if scale == 1 { 1.0 } else { 1.5 };
            owner.rt.set_system_text_scale(scale);
            settle_wait(&mut owner.rt);
        }
        Action::SetContrast(on) => {
            owner.rt.set_system_increased_contrast(on);
            settle_wait(&mut owner.rt);
        }
    }
    let snap = snap_of(&owner.rt, bug).map_err(|e| Failure::assert(HOST, e))?;
    owner.last = snap.clone();
    Ok(snap)
}

struct SearchSidebarHost;

impl Host for SearchSidebarHost {
    type App = SearchSidebarApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<SearchSidebarApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let a = dir.join(NAMES[0]);
        let b = dir.join(NAMES[1]);
        std::fs::write(&a, fixture_a())
            .map_err(|e| Failure::assert(HOST, format!("{}: {e}", a.display())))?;
        std::fs::write(&b, fixture_b())
            .map_err(|e| Failure::assert(HOST, format!("{}: {e}", b.display())))?;
        SearchSidebarApp::start(dir, [a, b], ctx.bug.clone())
    }

    fn act(
        &self,
        app: &mut SearchSidebarApp,
        action: Action,
        ctx: &HostCtx,
    ) -> Result<Snap, Failure> {
        let bug = ctx.bug.clone();
        app.run(move |owner| apply(owner, action, bug.as_deref()))
    }

    fn observe(&self, app: &SearchSidebarApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|owner| Ok(owner.last.clone())).ok()
    }
}

fn snapshot(w: &World<'_, Model>) -> Option<Snap> {
    w.snapshot(HOST)
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
}

fn stepped(
    pages: &[(usize, usize)],
    current: (usize, usize),
    forward: bool,
) -> Option<(usize, usize)> {
    let idx = pages.iter().position(|(p, _)| *p == current.0)?;
    let (p, n) = pages[idx];
    if current.1 >= n {
        return None;
    }
    if forward {
        if current.1 + 1 < n {
            Some((p, current.1 + 1))
        } else {
            let next = pages.get(idx + 1).copied().unwrap_or(pages[0]);
            Some((next.0, 0))
        }
    } else if current.1 > 0 {
        Some((p, current.1 - 1))
    } else {
        let prev = if idx > 0 {
            pages[idx - 1]
        } else {
            *pages.last()?
        };
        Some((prev.0, prev.1.saturating_sub(1)))
    }
}

fn open_fixture(m: &mut Model, fixture: u8) {
    if let Some(i) = m.tabs.iter().position(|t| t.fixture == fixture) {
        m.active = i;
    } else if m.tabs.len() < 2 {
        m.tabs.push(TabModel {
            fixture,
            query: String::new(),
            case_sensitive: false,
            whole_word: false,
            regex: false,
        });
        m.active = m.tabs.len() - 1;
    }
    m.expect_current = None;
    m.last_click = None;
}

pub(super) struct SearchSidebar;

impl Test for SearchSidebar {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "The Search sidebar's results, snippets, options, selection, Find bar integration and tab switching across two PDF fixtures, with an accessibility audit on every step".into(),
            ),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG_CLICK_NOOP.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SearchSidebarHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let snap = snapshot(w);
        let mut out = Vec::new();
        if m.tabs.is_empty() {
            out.push(Choice::exact(Action::OpenA).weight(10));
            out.push(Choice::exact(Action::OpenB).weight(1));
            return out;
        }
        let active_query = m.active_tab().map_or("", |t| t.query.as_str());
        if m.tabs.len() < 2 && active_query.is_empty() {
            if !m.tabs.iter().any(|t| t.fixture == 0) {
                out.push(Choice::exact(Action::OpenA).weight(3));
            }
            if !m.tabs.iter().any(|t| t.fixture == 1) {
                out.push(Choice::exact(Action::OpenB).weight(3));
            }
        }
        if m.tabs.len() == 2 {
            out.push(Choice::exact(Action::SwitchTab).weight(3));
            out.push(Choice::exact(Action::CloseActiveTab).weight(2));
        }
        let sidebar_visible = snap.as_ref().is_some_and(|s| s.sidebar_visible);
        if !sidebar_visible {
            out.push(Choice::exact(Action::OpenSidebar).weight(10));
        }
        for q in QUERIES {
            if q == active_query {
                continue;
            }
            let weight = if active_query.is_empty() {
                if sidebar_visible { 8 } else { 4 }
            } else {
                2
            };
            out.push(Choice::exact(Action::Search(q.to_string())).weight(weight));
        }
        if let Some(sn) = &snap
            && sidebar_visible
            && sn.total >= 2
        {
            let mut offered = false;
            for row in &sn.rows {
                if row.selected_app {
                    continue;
                }
                out.push(
                    Choice::exact(Action::ClickResult {
                        page: row.page,
                        k: row.k,
                    })
                    .weight(10),
                );
                offered = true;
            }
            if !offered {
                for row in &sn.rows {
                    out.push(
                        Choice::exact(Action::ClickResult {
                            page: row.page,
                            k: row.k,
                        })
                        .weight(2),
                    );
                }
            }
        }
        if sidebar_visible {
            out.push(Choice::exact(Action::ToggleCase).weight(2));
            out.push(Choice::exact(Action::ToggleWord).weight(2));
            out.push(Choice::exact(Action::ToggleRegex).weight(2));
            if snap.as_ref().is_some_and(|s| !s.search_edit.is_empty()) {
                out.push(Choice::exact(Action::ClearSearch).weight(1));
            }
        }
        if let Some(sn) = &snap
            && sn.total > 0
            && sn.current.is_some()
        {
            let weight = if sidebar_visible { 3 } else { 1 };
            out.push(Choice::exact(Action::NextMatch).weight(weight));
            out.push(Choice::exact(Action::PrevMatch).weight(weight));
        }
        let find_open = snap.as_ref().is_some_and(|s| s.find_open);
        let find_show_all = snap.as_ref().is_some_and(|s| s.find_show_all);
        if !find_open {
            out.push(Choice::exact(Action::ToggleFromFind).weight(2));
        } else {
            if find_show_all {
                out.push(Choice::exact(Action::ToggleFromFind).weight(3));
            }
            if snap.as_ref().is_some_and(|s| s.find_close) {
                out.push(Choice::exact(Action::CloseFindBar).weight(3));
            }
        }
        if (m.text_scale - 1.0).abs() > 0.01 {
            out.push(Choice::exact(Action::SetTextScale(1)).weight(1));
        } else {
            out.push(Choice::exact(Action::SetTextScale(2)).weight(1));
        }
        out.push(Choice::exact(Action::SetContrast(!m.contrast)).weight(1));
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let snap_before = snapshot(w);
        let m = &mut *w.state;
        match &action {
            Action::OpenA => open_fixture(m, 0),
            Action::OpenB => open_fixture(m, 1),
            Action::SwitchTab => {
                if m.tabs.len() == 2 {
                    m.active = 1 - m.active;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::CloseActiveTab => {
                if m.tabs.len() == 2 {
                    m.tabs.remove(m.active);
                    m.active = m.active.min(m.tabs.len() - 1);
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::OpenSidebar => {
                m.sidebar_open = true;
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ToggleFromFind => {
                if let Some(sn) = &snap_before
                    && sn.find_open
                    && sn.find_show_all
                {
                    m.sidebar_open = !m.sidebar_open;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::CloseFindBar => {
                let sidebar_visible = snap_before.as_ref().is_some_and(|s| s.sidebar_visible);
                if !sidebar_visible && let Some(t) = m.active_tab_mut() {
                    t.query.clear();
                    t.case_sensitive = false;
                    t.whole_word = false;
                    t.regex = false;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::Search(q) => {
                if let Some(t) = m.active_tab_mut() {
                    t.query = q.clone();
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ClearSearch => {
                if let Some(t) = m.active_tab_mut() {
                    t.query.clear();
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ToggleCase => {
                if let Some(t) = m.active_tab_mut() {
                    t.case_sensitive = !t.case_sensitive;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ToggleWord => {
                if let Some(t) = m.active_tab_mut() {
                    t.whole_word = !t.whole_word;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ToggleRegex => {
                if let Some(t) = m.active_tab_mut() {
                    t.regex = !t.regex;
                }
                m.expect_current = None;
                m.last_click = None;
            }
            Action::ClickResult { page, k } => {
                m.expect_current = Some((*page, *k));
                m.last_click = Some((*page, *k));
            }
            Action::NextMatch | Action::PrevMatch => {
                let forward = matches!(&action, Action::NextMatch);
                let target = match &snap_before {
                    Some(sn) => sn.current.and_then(|cur| stepped(&sn.pages, cur, forward)),
                    None => None,
                };
                m.expect_current = target;
                m.last_click = None;
            }
            Action::SetTextScale(scale) => {
                m.text_scale = if *scale == 1 { 1.0 } else { 1.5 };
                m.expect_current = None;
                m.last_click = None;
            }
            Action::SetContrast(on) => {
                m.contrast = *on;
                m.expect_current = None;
                m.last_click = None;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let Some(raw) = w.snapshot(HOST).cloned() else {
            return Err(Failure::assert(HOST, "missing snapshot"));
        };
        let snap: Snap = serde_json::from_value(raw)
            .map_err(|e| Failure::assert(HOST, format!("snapshot: {e}")))?;
        let m = &*w.state;
        let fail = |name: &str, what: String| {
            Failure::assert(name, format!("{what}; model={m:?}; snap={snap:?}"))
        };

        if !snap.audit.is_empty() {
            return Err(fail("a11y-audit", snap.audit.join("; ")));
        }
        if (snap.text_scale - m.text_scale).abs() > 1e-3 {
            return Err(fail(
                "text-scale",
                format!(
                    "text scale {} != expected {}",
                    snap.text_scale, m.text_scale
                ),
            ));
        }
        if snap.contrast != m.contrast {
            return Err(fail(
                "contrast",
                format!("contrast {} != expected {}", snap.contrast, m.contrast),
            ));
        }
        if m.tabs.is_empty() {
            if snap.tabs != 0 {
                return Err(fail(
                    "tabs",
                    format!("no tabs expected, have {}", snap.tabs),
                ));
            }
            return Ok(());
        }
        if snap.tabs != m.tabs.len() {
            return Err(fail(
                "tabs",
                format!("tab count {} != expected {}", snap.tabs, m.tabs.len()),
            ));
        }
        if snap.active != m.active {
            return Err(fail(
                "active",
                format!("active tab {} != expected {}", snap.active, m.active),
            ));
        }
        let Some(active) = m.active_tab() else {
            return Err(fail("active-tab", "model has no active tab".to_string()));
        };
        let want_name = NAMES[active.fixture as usize];
        if snap.active_name != want_name {
            return Err(fail(
                "active-name",
                format!(
                    "active file {:?} != expected {:?}",
                    snap.active_name, want_name
                ),
            ));
        }
        if snap.page_count != PAGES[active.fixture as usize] {
            return Err(fail(
                "page-count",
                format!(
                    "page count {} != expected {}",
                    snap.page_count, PAGES[active.fixture as usize]
                ),
            ));
        }
        if snap.sidebar_visible != m.sidebar_open {
            return Err(fail(
                "sidebar",
                format!(
                    "sidebar visible {} != expected {}",
                    snap.sidebar_visible, m.sidebar_open
                ),
            ));
        }
        if snap.query != active.query {
            return Err(fail(
                "query",
                format!(
                    "search query {:?} != expected {:?}",
                    snap.query, active.query
                ),
            ));
        }
        if snap.search_edit != active.query {
            return Err(fail(
                "search-edit",
                format!(
                    "search field {:?} != active tab query {:?}",
                    snap.search_edit, active.query
                ),
            ));
        }
        if snap.options.case_sensitive != active.case_sensitive
            || snap.options.whole_word != active.whole_word
            || snap.options.regex != active.regex
        {
            return Err(fail(
                "options",
                format!(
                    "options {:?} != expected ({}, {}, {})",
                    snap.options, active.case_sensitive, active.whole_word, active.regex
                ),
            ));
        }
        if snap.next_pending {
            return Err(fail(
                "search-pending",
                "a search is still pending after the step settled".to_string(),
            ));
        }
        if let Some(err) = &snap.error {
            return Err(fail("search-error", format!("search failed: {err}")));
        }
        if !active.query.trim().is_empty() && !snap.done {
            return Err(fail(
                "search-done",
                format!("search for {:?} isn't done", active.query),
            ));
        }
        let page_sum: usize = snap.pages.iter().map(|(_, n)| *n).sum();
        if page_sum != snap.total {
            return Err(fail(
                "page-total",
                format!("page counts sum to {page_sum} but total is {}", snap.total),
            ));
        }
        match snap.doc_total {
            Some(dt) => {
                if snap.total != dt {
                    return Err(fail(
                        "match-count",
                        format!(
                            "search total {} != document count {dt} for {:?} {:?}",
                            snap.total, snap.query, snap.options
                        ),
                    ));
                }
            }
            None if !active.query.trim().is_empty() => {
                return Err(fail(
                    "doc-total",
                    format!("no independent document count for {:?}", active.query),
                ));
            }
            None => {}
        }
        if let Some((p, k)) = snap.current {
            let Some((_, n)) = snap.pages.iter().find(|(pg, _)| *pg == p) else {
                return Err(fail(
                    "current-page",
                    format!("current hit page {p} isn't in pages {:?}", snap.pages),
                ));
            };
            if k >= *n {
                return Err(fail(
                    "current-k",
                    format!("current hit ({p}, {k}) exceeds page count {n}"),
                ));
            }
            let expect_pos: usize = snap
                .pages
                .iter()
                .filter(|(pg, _)| *pg < p)
                .map(|(_, n)| *n)
                .sum::<usize>()
                + k;
            if snap.position != Some(expect_pos) {
                return Err(fail(
                    "position",
                    format!("position {:?} != expected {expect_pos}", snap.position),
                ));
            }
        } else if snap.position.is_some() {
            return Err(fail(
                "position-none",
                format!("position {:?} without a current hit", snap.position),
            ));
        }
        if let Some(exp) = m.expect_current
            && snap.current != Some(exp)
        {
            return Err(fail(
                "expected-current",
                format!("current hit {:?} != expected {:?}", snap.current, exp),
            ));
        }
        if let Some((p, k)) = m.last_click {
            if snap.current != Some((p, k)) {
                return Err(fail(
                    "click-current",
                    format!("clicked ({p}, {k}) but current hit is {:?}", snap.current),
                ));
            }
            if !(snap.view_page == p || snap.hit_in_viewport) {
                return Err(fail(
                    "click-page",
                    format!(
                        "clicked ({p}, {k}) but viewer is on page {} (hit in viewport: {})",
                        snap.view_page, snap.hit_in_viewport
                    ),
                ));
            }
            if snap.sidebar_visible && !snap.current_row_mounted {
                return Err(fail(
                    "click-row-mounted",
                    format!("clicked row sr-{p}-{k} isn't mounted after the click"),
                ));
            }
        }
        if snap.sidebar_visible {
            if !snap.panel_mounted {
                return Err(fail(
                    "search-panel",
                    format!("search panel isn't mounted: {}", snap.panel_detail),
                ));
            }
            if !snap.panel_fits {
                return Err(fail(
                    "search-panel-fit",
                    format!("search panel overflows the sidebar: {}", snap.panel_detail),
                ));
            }
            if snap.total > 0 {
                if !snap.results_mounted {
                    return Err(fail(
                        "results-list",
                        "search-results-list isn't mounted with matches".to_string(),
                    ));
                }
                if snap.rows.is_empty() {
                    return Err(fail(
                        "rows",
                        "no result rows are mounted with matches".to_string(),
                    ));
                }
                if snap.cached_pages > MAX_CACHED_PAGES {
                    return Err(fail(
                        "cache-bound",
                        format!(
                            "{} cached snippet pages exceed {MAX_CACHED_PAGES}",
                            snap.cached_pages
                        ),
                    ));
                }
                for row in &snap.rows {
                    let selected = snap.current == Some((row.page, row.k));
                    if row.selected_app != selected {
                        return Err(fail(
                            "row-selected",
                            format!(
                                "sr-{}-{} selected_app={} but current is {:?}",
                                row.page, row.k, row.selected_app, snap.current
                            ),
                        ));
                    }
                    if row.selected_a11y != selected {
                        return Err(fail(
                            "row-a11y-selected",
                            format!(
                                "sr-{}-{} selected_a11y={} but current is {:?}",
                                row.page, row.k, row.selected_a11y, snap.current
                            ),
                        ));
                    }
                    let Some(sn) = &row.snippet else {
                        return Err(fail(
                            "row-snippet",
                            format!("sr-{}-{} has no cached snippet", row.page, row.k),
                        ));
                    };
                    if sn.text.is_empty() {
                        return Err(fail(
                            "row-snippet-empty",
                            format!("sr-{}-{} has an empty snippet", row.page, row.k),
                        ));
                    }
                    if sn.start >= sn.end || sn.end > sn.text.len() {
                        return Err(fail(
                            "row-highlight-range",
                            format!(
                                "sr-{}-{} highlight {}..{} is invalid for {:?}",
                                row.page, row.k, sn.start, sn.end, sn.text
                            ),
                        ));
                    }
                    if !sn.text.is_char_boundary(sn.start)
                        || !sn.text.is_char_boundary(sn.end)
                        || sn.text[sn.start..sn.end].is_empty()
                    {
                        return Err(fail(
                            "row-highlight-utf8",
                            format!(
                                "sr-{}-{} highlight {}..{} isn't a non-empty UTF-8 span of {:?}",
                                row.page, row.k, sn.start, sn.end, sn.text
                            ),
                        ));
                    }
                }
                if snap.done && snap.current.is_none() {
                    return Err(fail(
                        "current-missing",
                        "matches exist but no hit is current".to_string(),
                    ));
                }
                if snap.current.is_some() && !snap.current_row_mounted {
                    return Err(fail(
                        "current-row",
                        format!("current hit {:?} has no mounted row", snap.current),
                    ));
                }
            } else {
                if snap.results_mounted {
                    return Err(fail(
                        "results-list-empty",
                        "search-results-list is mounted with no matches".to_string(),
                    ));
                }
                if !snap.rows.is_empty() {
                    return Err(fail(
                        "rows-empty",
                        format!(
                            "{} result rows are mounted with no matches",
                            snap.rows.len()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}
