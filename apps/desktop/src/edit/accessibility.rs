//! Standards and accessibility inspector: conformance findings and guided repair.
//!
//! The check runs off the UI thread and is cached by the active tab and its edit state, so
//! opening the dialog (or reading the Standards row in Properties ▸ Info) is instant once a
//! report exists. Repairs use one undoable Op; after applying, the check runs again at once so
//! the Findings pane shows which rows flipped.

use crate::app::App;
use crate::chrome;
use reader_core::{CancelToken, Document, PixelRect, Rect, RenderRequest};
use reader_i18n::t;
use reader_ops::edit::accessibility::{
    AccessibilityRepairSpec, FigureAltFix, FigureFix, is_weak_alt, validate_bcp47,
};
use reader_ops::edit::{Op, OpResult, PageGeom};
use reader_ops::inspect::{
    CheckSection, CheckStatus, FigureMissingAlt, Inspector, StandardCheck, StandardsReport,
};
use rune::time::Instant;
use rune::{
    Align, Color, El, GrowthSpec, Icon, Pixels, ScrollSpec, SurfaceFit, TextEdit, Tx, col, el,
    icon, row, text,
};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Dialog, Kit, SegmentedControl, TextInput,
};
use rune_theme_opencode::icons as ic;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long the post-action hint pill stays on screen.
const PILL_LIFE: Duration = Duration::from_secs(6);
/// Fixed height of a pane's head strip.
const HEAD_H: f32 = 44.0;
/// Height of a findings row.
const CHECK_ROW_H: f32 = 44.0;
/// Height of a guided figure row.
const FIGURE_ROW_H: f32 = 104.0;
/// The figure preview tile's side.
const FIGURE_TILE: f32 = 72.0;
/// Instances shown before "Show all".
const INSTANCE_PREVIEW: usize = 5;
/// Rendered crop long side in pixels (2× the 72 pt tile, for sharp displays).
const CROP_PX: f32 = 144.0;
/// How many figure rows beyond the Repair pane's view, above and below, previews render ahead: one
/// dialog body (four rows, 4 * (FIGURE_ROW_H + 8) = 448 pt), so scrolling a screenful lands on
/// finished previews.
const CROP_LOOKAHEAD_ROWS: usize = 4;
/// Bytes of crops kept for figures that have left the view, so scrolling back shows them at
/// once; the one that left longest ago goes first. Crops near the view are kept whatever this
/// says, so every figure shows its preview however long the list. A crop is at most 144×144 RGBA
/// (81 KiB): 4 MiB keeps about fifty.
const CROP_KEEP_BYTES: usize = 4 << 20;

/// A warning triangle with an exclamation mark; not in the theme's icon set at 16 pt.
pub static TRIANGLE_EXCLAMATION: Icon = Icon {
    name: "triangle-exclamation",
    view: 16.0,
    body: r#"<path d="M7.1 2.6a1.04 1.04 0 0 1 1.8 0l5.5 9.9A1 1 0 0 1 13.5 14h-11a1 1 0 0 1-.9-1.5L7.1 2.6Z" fill="none" stroke="currentColor" stroke-linejoin="round"/><path d="M8 6.1v3.2M8 11.3v.1" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    Findings,
    Repair,
}

struct CropData {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// Where a figure's preview comes from: its place in the report, its 0-based page and its box in
/// displayed page space (none: the whole page).
#[derive(Clone)]
struct CropPlan {
    order: usize,
    page: usize,
    rect: Option<[f32; 4]>,
}

struct Checked {
    report: StandardsReport,
    plans: HashMap<String, CropPlan>,
}

struct CropMsg {
    seq: u64,
    key: String,
    crop: Option<CropData>,
}

struct Held {
    px: Pixels,
    w: f32,
    h: f32,
    bytes: usize,
    /// When the figure was last near the view (or rendered).
    used: u64,
}

/// Figure previews, rendered one at a time as their tiles near the Repair pane's view (those on
/// screen first) and dropped, the one that left the view longest ago first, once those away from
/// it pass `CROP_KEEP_BYTES`.
#[derive(Default)]
struct Crops {
    held: HashMap<String, Held>,
    /// Figures whose tile is on screen.
    shown: HashSet<String>,
    /// Figures whose tile is within `CROP_LOOKAHEAD` of the view.
    near: HashSet<String>,
    /// Figures whose crop couldn't be rendered, not tried again for this report.
    failed: HashSet<String>,
    tick: u64,
}

impl Crops {
    fn get(&self, key: &str) -> Option<(&Pixels, f32, f32)> {
        self.held.get(key).map(|h| (&h.px, h.w, h.h))
    }

    fn touch(&mut self, key: &str) {
        self.tick += 1;
        if let Some(h) = self.held.get_mut(key) {
            h.used = self.tick;
        }
    }

    #[cfg(test)]
    fn set_shown(&mut self, key: &str, on: bool) {
        if on {
            self.shown.insert(key.to_string());
        } else {
            self.shown.remove(key);
            if !self.in_view(key) {
                self.touch(key);
                self.evict();
            }
        }
    }

    #[cfg(test)]
    fn set_near(&mut self, key: &str, on: bool) {
        if on {
            self.near.insert(key.to_string());
        } else {
            self.near.remove(key);
            self.shown.remove(key);
        }
        self.touch(key);
        if !on {
            self.evict();
        }
    }

    /// The view's row window moved: `shown` are the rows on screen and `near` those within
    /// `CROP_LOOKAHEAD_ROWS`. Keys that left the view are touched so they evict oldest first.
    fn set_window(&mut self, shown: HashSet<String>, near: HashSet<String>) {
        let mut leaving: Vec<String> = self
            .shown
            .iter()
            .chain(self.near.iter())
            .filter(|k| !shown.contains(*k) && !near.contains(*k))
            .cloned()
            .collect();
        leaving.sort_unstable();
        leaving.dedup();
        for key in leaving {
            self.touch(&key);
        }
        self.shown = shown;
        self.near = near;
        let mut entering: Vec<String> = self
            .shown
            .iter()
            .chain(self.near.iter())
            .cloned()
            .collect();
        entering.sort_unstable();
        entering.dedup();
        for key in entering {
            self.touch(&key);
        }
        self.evict();
    }

    fn is_empty(&self) -> bool {
        self.held.is_empty() && self.failed.is_empty() && self.shown.is_empty() && self.near.is_empty()
    }

    /// Every tile left the view (the pane or the dialog closed).
    fn leave_all(&mut self) {
        let left: Vec<String> = self.near.drain().chain(self.shown.drain()).collect();
        for key in left {
            self.touch(&key);
        }
        self.evict();
    }

    /// The figure to render next: one on screen, else one near it, earliest in the report.
    fn next(&self, plans: &HashMap<String, CropPlan>) -> Option<String> {
        let wanted = |set: &HashSet<String>| {
            set.iter()
                .filter(|k| !self.held.contains_key(*k) && !self.failed.contains(*k))
                .filter_map(|k| plans.get(k).map(|p| (p.order, k)))
                .min()
                .map(|(_, k)| k.clone())
        };
        wanted(&self.shown).or_else(|| wanted(&self.near))
    }

    fn insert(&mut self, key: String, c: CropData) {
        self.tick += 1;
        let bytes = c.rgba.len();
        let (w, h) = (c.width as f32, c.height as f32);
        let px = Pixels::from_rgba(c.width, c.height, c.rgba);
        let used = self.tick;
        self.held.insert(key, Held { px, w, h, bytes, used });
        self.evict();
    }

    /// Whether figure `key`'s tile is on screen or near it.
    fn in_view(&self, key: &str) -> bool {
        self.near.contains(key) || self.shown.contains(key)
    }

    /// Bytes held for figures away from the view.
    fn away_bytes(&self) -> usize {
        self.held
            .iter()
            .filter(|(k, _)| !self.in_view(k))
            .map(|(_, h)| h.bytes)
            .sum()
    }

    fn evict(&mut self) {
        let mut away = self.away_bytes();
        while away > CROP_KEEP_BYTES {
            let Some(oldest) = self
                .held
                .iter()
                .filter(|(k, _)| !self.in_view(k))
                .min_by_key(|(_, h)| h.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(h) = self.held.remove(&oldest) {
                away -= h.bytes;
            }
        }
    }

    fn retain_where(&mut self, keep: impl Fn(&str) -> bool) {
        self.held.retain(|k, _| keep(k));
        self.failed.retain(|k| keep(k));
        // A figure that left the report took its tile with it.
        self.shown.retain(|k| keep(k));
        self.near.retain(|k| keep(k));
    }

    fn retain(&mut self, keys: &HashSet<String>) {
        self.retain_where(|k| keys.contains(k));
    }

    fn retain_plans(&mut self, plans: &HashMap<String, CropPlan>) {
        self.retain_where(|k| plans.contains_key(k));
    }

    fn clear(&mut self) {
        self.held.clear();
        self.failed.clear();
    }
}

struct CheckMsg {
    job: u64,
    key: (u64, u64),
    result: Result<Checked, String>,
}

struct PendingRepair {
    key: (u64, u64),
    before_fails: usize,
    before_fail_ids: HashSet<String>,
    figure_fixes: usize,
    /// Guided figure fixes applied: (1-based page, 1-based display index, decorative).
    figure_details: Vec<(usize, usize, bool)>,
}

/// One row of the flattened Findings list: sections, claims note, checks, expanded instances and
/// their "Show all" button.
#[derive(Clone, Copy, Debug)]
enum FindingRow {
    SectionHeader {
        section: CheckSection,
        total: usize,
        fail: usize,
        warn: usize,
        show_summary: bool,
    },
    ClaimsNote,
    Check(usize),
    Instance {
        check_idx: usize,
        inst_idx: usize,
        is_last: bool,
    },
    ShowAll {
        check_idx: usize,
        total: usize,
    },
}

#[derive(Clone)]
struct FindingsMeta {
    key: (u64, u64),
    checks_len: usize,
    report_ver: u64,
    findings_ver: u64,
    expanded_len: usize,
    show_all_len: usize,
}

impl FindingsMeta {
    fn matches(
        &self,
        key: Option<(u64, u64)>,
        checks_len: usize,
        report_ver: u64,
        findings_ver: u64,
        expanded_len: usize,
        show_all_len: usize,
    ) -> bool {
        Some(self.key) == key
            && self.checks_len == checks_len
            && self.report_ver == report_ver
            && self.findings_ver == findings_ver
            && self.expanded_len == expanded_len
            && self.show_all_len == show_all_len
    }
}

/// A small stack buffer for formatting virtual row keys without a heap allocation.
struct StackKey {
    buf: [u8; 64],
    len: usize,
}

impl StackKey {
    fn new() -> Self {
        Self { buf: [0; 64], len: 0 }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl std::fmt::Write for StackKey {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len + bytes.len();
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

pub struct State {
    pub open: bool,
    pub pane: Pane,
    /// The report and the `(tab id, EditDoc::state_mark)` it was made for.
    pub cached: Option<(u64, u64, Arc<StandardsReport>)>,
    rx: Option<Receiver<CheckMsg>>,
    job: u64,
    cancel: Option<CancelToken>,
    job_key: Option<(u64, u64)>,
    /// Check ids whose instances are expanded.
    pub expanded: HashSet<String>,
    show_all: HashSet<String>,
    findings_rows: Option<(FindingsMeta, Arc<Vec<FindingRow>>)>,
    report_ver: u64,
    findings_ver: u64,
    /// After a repair: the `(tab id, state_mark)` it produced, how many checks failed before it,
    /// which rows flipped, and whether Undo ran.
    pub repaired_key: Option<(u64, u64)>,
    pub before_fails: Option<usize>,
    pub fixed_ids: HashSet<String>,
    pub undone_banner: bool,
    pending_repair: Option<PendingRepair>,
    /// Repair draft, kept for the active tab while its dialog is closed and reopened.
    pub auto_fix: bool,
    pub what_changes_open: bool,
    pub title: TextEdit,
    pub lang: TextEdit,
    pub figure_alts: HashMap<String, TextEdit>,
    pub figure_decorative: HashSet<String>,
    /// White-paper previews by figure key, and where each comes from for the report `plans_key`.
    crops: Crops,
    plans: HashMap<String, CropPlan>,
    plans_key: Option<(u64, u64)>,
    /// The crop being rendered: its sequence number, figure key and cancel token.
    crop_job: Option<(u64, String, CancelToken)>,
    crop_rx: Option<Receiver<CropMsg>>,
    crop_seq: u64,
    /// The Repair list's last visible index range, and the report key it was synced for.
    visible_figures: Option<std::ops::Range<usize>>,
    crops_synced_key: Option<(u64, u64)>,
    figures_list_gen: u64,
    pub error: Option<String>,
    pub done_pill: Option<(String, Instant)>,
    pub jump_pill: Option<(String, Instant)>,
    draft_tab: Option<u64>,
    check_failed: bool,
    check_error: Option<String>,
    checking_pages: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            pane: Pane::default(),
            cached: None,
            rx: None,
            job: 0,
            cancel: None,
            job_key: None,
            expanded: HashSet::new(),
            show_all: HashSet::new(),
            findings_rows: None,
            report_ver: 0,
            findings_ver: 0,
            repaired_key: None,
            before_fails: None,
            fixed_ids: HashSet::new(),
            undone_banner: false,
            pending_repair: None,
            auto_fix: true,
            what_changes_open: false,
            title: TextEdit::default(),
            lang: TextEdit::default(),
            figure_alts: HashMap::new(),
            figure_decorative: HashSet::new(),
            crops: Crops::default(),
            plans: HashMap::new(),
            plans_key: None,
            crop_job: None,
            crop_rx: None,
            crop_seq: 0,
            visible_figures: None,
            crops_synced_key: None,
            figures_list_gen: 0,
            error: None,
            done_pill: None,
            jump_pill: None,
            draft_tab: None,
            check_failed: false,
            check_error: None,
            checking_pages: 0,
        }
    }
}

/// The active tab's check key: its id and current edit state mark.
fn current_key(s: &App) -> Option<(u64, u64)> {
    let tab = s.tab()?;
    tab.doc.as_ref()?;
    let mark = tab.edit.editor.as_ref().map_or(0, |e| e.doc.state_mark());
    Some((tab.id, mark))
}

/// `(tab id, mark)` of the cached report, when it is for the active tab's current state.
fn cached_for(s: &App) -> Option<(u64, u64, &StandardsReport)> {
    let key = current_key(s)?;
    let st = &s.edit.a11y;
    let (id, mark, report) = st.cached.as_ref()?;
    (*id == key.0 && *mark == key.1).then_some((*id, *mark, report.as_ref()))
}

fn cached_arc(s: &App) -> Option<Arc<StandardsReport>> {
    let key = current_key(s)?;
    let st = &s.edit.a11y;
    let (id, mark, report) = st.cached.as_ref()?;
    (*id == key.0 && *mark == key.1).then(|| Arc::clone(report))
}

fn reset_crops_window(st: &mut State) {
    st.visible_figures = None;
    st.crops_synced_key = None;
    st.figures_list_gen = st.figures_list_gen.wrapping_add(1);
}

pub fn open(s: &mut App, pane: Pane, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    s.popup = None;
    {
        let st = &mut s.edit.a11y;
        st.open = true;
        st.pane = pane;
        st.error = None;
        if pane != Pane::Repair {
            reset_crops_window(st);
        }
    }
    ensure_cached(s);
    tx.focus_when_shown("a11y-pane", false);
}

pub fn close(s: &mut App) {
    let st = &mut s.edit.a11y;
    st.open = false;
    reset_crops_window(st);
    st.crops.leave_all();
    cancel_crop(st);
}

/// Start a background check when no report is cached for the active tab's current state.
pub fn ensure_cached(s: &mut App) {
    let Some(key) = current_key(s) else { return };
    if cached_for(s).is_some() {
        sync_draft(s);
        return;
    }
    if s.edit.a11y.rx.is_some() && s.edit.a11y.job_key == Some(key) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    let path = tab.path.clone();
    let pw = super::document::password(&path);
    let cancel = CancelToken::new();
    let (send, rx) = channel();
    let job = {
        let st = &mut s.edit.a11y;
        st.job = st.job.wrapping_add(1);
        if let Some(old) = st.cancel.replace(cancel.clone()) {
            old.cancel();
        }
        st.rx = Some(rx);
        st.job_key = Some(key);
        st.check_failed = false;
        st.check_error = None;
        st.checking_pages = doc.page_count();
        st.job
    };
    crate::background::spawn("accessibility-check", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Index);
        let result = run_check(&doc, &path, pw.as_deref(), &cancel);
        let _ = send.send(CheckMsg { job, key, result });
        crate::boot::wake();
    })
    .expect("spawn accessibility check");
}

/// The cached report for the active tab's current state, if any.
pub fn cached_report(s: &App) -> Option<&StandardsReport> {
    cached_for(s).map(|(_, _, r)| r)
}

fn inspector_for(doc: &Document, path: &Path, pw: Option<&str>) -> Result<Inspector, String> {
    if let Some(insp) = Inspector::from_document(doc) {
        return Ok(insp);
    }
    let bytes = crate::files::bytes(path).map_err(|e| e.to_string())?;
    Inspector::open(Arc::new(bytes), pw).map_err(|e| e.to_string())
}

fn run_check(
    doc: &Document,
    path: &Path,
    pw: Option<&str>,
    cancel: &CancelToken,
) -> Result<Checked, String> {
    let insp = inspector_for(doc, path, pw)?;
    let report = insp
        .standards(cancel)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "cancelled".to_string())?;
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let plans = report
        .figures_missing_alt
        .iter()
        .enumerate()
        .map(|(order, f)| {
            let page = f.page.saturating_sub(1);
            let rect = f.bbox.and_then(|b| bbox_to_page(&insp, page, b));
            (figure_key(f), CropPlan { order, page, rect })
        })
        .collect();
    Ok(Checked { report, plans })
}

fn figure_key(f: &FigureMissingAlt) -> String {
    format!("{}:{}", f.page, f.index)
}

/// Transform a PDF user-space BBox into displayed page space via `PageGeom::to_page`,
/// handling `/Rotate` and non-zero `CropBox` / `MediaBox` origins.
fn bbox_to_page(insp: &Inspector, page: usize, bbox: [f32; 4]) -> Option<[f32; 4]> {
    let [bx0, by0, bx1, by1] = bbox;
    if !bx0.is_finite() || !by0.is_finite() || !bx1.is_finite() || !by1.is_finite() {
        return None;
    }
    let facts = insp.page_facts(page).ok()?;
    let geom = PageGeom {
        media: facts.media_box.map(f64::from),
        crop: facts.crop_box.map(f64::from),
        rotate: facts.rotation.rem_euclid(360) / 90 * 90,
    };
    let to_page = geom.to_page();
    let corners = [
        (f64::from(bx0), f64::from(by0)),
        (f64::from(bx1), f64::from(by0)),
        (f64::from(bx1), f64::from(by1)),
        (f64::from(bx0), f64::from(by1)),
    ];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (cx, cy) in corners {
        let p = to_page * kurbo::Point::new(cx, cy);
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Some([x0 as f32, y0 as f32, x1 as f32, y1 as f32])
}

/// Render a missing figure's page crop (or its whole page without a usable box) on white paper,
/// long side at most 144 px.
fn render_crop(doc: &Document, plan: &CropPlan, cancel: &CancelToken) -> Option<CropData> {
    let page = plan.page;
    if page >= doc.page_count() || cancel.is_cancelled() {
        return None;
    }
    let size = doc
        .page_size(page)
        .ok()
        .filter(|sz| sz.w.is_finite() && sz.h.is_finite() && sz.w >= 2.0 && sz.h >= 2.0);
    let mut rendered = None;
    if let (Some([mut x0, mut y0, mut x1, mut y1]), Some(sz)) = (plan.rect, size) {
        let max_x0 = (sz.w - 1.0).max(0.0);
        let max_y0 = (sz.h - 1.0).max(0.0);
        x0 = x0.clamp(0.0, max_x0);
        x1 = x1.clamp((x0 + 1.0).min(sz.w), sz.w);
        y0 = y0.clamp(0.0, max_y0);
        y1 = y1.clamp((y0 + 1.0).min(sz.h), sz.h);
        let (rw, rh) = ((x1 - x0).max(4.0), (y1 - y0).max(4.0));
        let rect = Rect::from_xywh(x0, y0, rw, rh);
        let mut scale = (CROP_PX / rw.max(rh)).clamp(0.05, 8.0);
        let mut region = PixelRect::covering(rect, scale);
        // Covering both edges can add 1 px when the origin is fractional; step `scale` down so the
        // preview stays within the documented `CROP_PX` cap without clipping either edge.
        while region.w.max(region.h) > CROP_PX as u32 {
            let next = scale * (CROP_PX - 1.0) / region.w.max(region.h) as f32;
            if !(next > 0.0 && next < scale) {
                break;
            }
            scale = next;
            region = PixelRect::covering(rect, scale);
        }
        let mut req = RenderRequest::page(page, scale).region(region);
        req.background = [255, 255, 255, 255];
        if let Ok(bmp) = doc.render(&req, cancel) {
            rendered = Some(CropData { width: bmp.width, height: bmp.height, rgba: bmp.data });
        }
    }
    if rendered.is_none()
        && let Some(sz) = size
    {
        let scale = (CROP_PX / sz.w.max(sz.h).max(1.0)).clamp(0.02, 4.0);
        let mut req = RenderRequest::page(page, scale);
        req.background = [255, 255, 255, 255];
        if let Ok(bmp) = doc.render(&req, cancel) {
            rendered = Some(CropData { width: bmp.width, height: bmp.height, rgba: bmp.data });
        }
    }
    rendered
}

fn cancel_crop(st: &mut State) {
    if let Some((_, _, cancel)) = st.crop_job.take() {
        cancel.cancel();
    }
    st.crop_rx = None;
}

/// The Repair list's visible rows moved: keep only the on-screen rows and those within
/// `CROP_LOOKAHEAD_ROWS` of them, cancel a crop that left the window, and request the next one.
fn update_visible_figures(s: &mut App, visible: std::ops::Range<usize>) {
    let Some(key) = current_key(s) else { return };
    if s.edit.a11y.visible_figures.as_ref() == Some(&visible)
        && s.edit.a11y.crops_synced_key == Some(key)
    {
        return;
    }
    let Some(report) = cached_arc(s) else { return };
    let figs = &report.figures_missing_alt;
    let len = figs.len();
    let shown_start = visible.start.min(len);
    let shown_end = visible.end.min(len);
    let shown: HashSet<String> = (shown_start..shown_end).map(|i| figure_key(&figs[i])).collect();
    let (near_start, near_end) = if visible.is_empty() {
        if len > 0 { (0, CROP_LOOKAHEAD_ROWS.min(len)) } else { (0, 0) }
    } else {
        (
            visible.start.saturating_sub(CROP_LOOKAHEAD_ROWS).min(len),
            (visible.end + CROP_LOOKAHEAD_ROWS).min(len),
        )
    };
    let near: HashSet<String> = (near_start..near_end).map(|i| figure_key(&figs[i])).collect();
    let st = &mut s.edit.a11y;
    st.visible_figures = Some(visible);
    st.crops_synced_key = Some(key);
    st.crops.set_window(shown, near);
    if st.crop_job.as_ref().is_some_and(|(_, k, _)| !st.crops.in_view(k)) {
        cancel_crop(st);
    }
    pump_crops(s);
}

/// Start rendering the next wanted crop, one at a time, when none is running.
fn pump_crops(s: &mut App) {
    if s.edit.a11y.crop_job.is_some() {
        return;
    }
    let Some(key) = current_key(s) else { return };
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    let st = &mut s.edit.a11y;
    if !st.open || st.pane != Pane::Repair || st.plans_key != Some(key) {
        return;
    }
    let Some(figure) = st.crops.next(&st.plans) else { return };
    let Some(plan) = st.plans.get(&figure).cloned() else { return };
    let cancel = CancelToken::new();
    let (send, rx) = channel();
    st.crop_seq = st.crop_seq.wrapping_add(1);
    let seq = st.crop_seq;
    let job_key = figure.clone();
    let job_cancel = cancel.clone();
    let spawned = crate::background::spawn("accessibility-crop", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Render);
        let crop = render_crop(&doc, &plan, &job_cancel);
        let crop = if job_cancel.is_cancelled() { None } else { crop };
        let _ = send.send(CropMsg { seq, key: job_key, crop });
        crate::boot::wake();
    });
    match spawned {
        Ok(()) => {
            st.crop_job = Some((seq, figure, cancel));
            st.crop_rx = Some(rx);
        }
        Err(e) => tracing::warn!("accessibility crop: {e}"),
    }
}

/// Take a finished crop. True when one landed.
fn poll_crops(s: &mut App) -> bool {
    let Some(msg) = s.edit.a11y.crop_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
        return false;
    };
    let key = current_key(s);
    let st = &mut s.edit.a11y;
    if st.crop_job.as_ref().map(|(seq, _, _)| *seq) != Some(msg.seq) {
        return false;
    }
    let Some((_, _, cancel)) = st.crop_job.take() else { return false };
    st.crop_rx = None;
    let landed = match msg.crop {
        Some(c) if st.plans_key.is_some() && st.plans_key == key => {
            st.crops.insert(msg.key, c);
            true
        }
        None if !cancel.is_cancelled() => {
            st.crops.failed.insert(msg.key);
            false
        }
        _ => false,
    };
    pump_crops(s);
    landed
}

/// Whether figure `key`'s preview is rendered and held.
pub fn has_figure_preview(s: &App, key: &str) -> bool {
    s.edit.a11y.crops.get(key).is_some()
}

/// Clear post-repair UI markers as soon as the active tab or its edit state mark moves away from
/// the repaired state (for example via global Cmd+Z / Ctrl+Z or another edit).
fn clear_stale_repair(s: &mut App) -> bool {
    let key = current_key(s);
    let st = &mut s.edit.a11y;
    if st.repaired_key.is_some() && key != st.repaired_key {
        st.repaired_key = None;
        st.before_fails = None;
        st.fixed_ids.clear();
        st.done_pill = None;
        return true;
    }
    false
}

/// Keep the repair draft for the active tab and align it with the current report's figures.
fn sync_draft(s: &mut App) {
    clear_stale_repair(s);
    let Some(key) = current_key(s) else { return };
    let Some((id, mark, report)) = s.edit.a11y.cached.clone() else { return };
    if (id, mark) != key {
        return;
    }
    let st = &mut s.edit.a11y;
    if st.draft_tab != Some(id) {
        st.draft_tab = Some(id);
        st.auto_fix = true;
        st.what_changes_open = false;
        st.title = TextEdit::new(report.doc_title.clone().unwrap_or_default());
        let valid_lang = report
            .catalog_lang
            .as_deref()
            .filter(|l| validate_bcp47(l.trim()))
            .unwrap_or_default();
        st.lang = TextEdit::new(valid_lang);
        st.figure_alts.clear();
        st.figure_decorative.clear();
        st.crops.leave_all();
        st.crops.clear();
        cancel_crop(st);
        st.error = None;
        st.expanded.clear();
        st.show_all.clear();
        st.findings_ver = st.findings_ver.wrapping_add(1);
        st.repaired_key = None;
        st.before_fails = None;
        st.fixed_ids.clear();
        st.undone_banner = false;
        st.pending_repair = None;
        reset_crops_window(st);
    } else {
        if st.title.text.is_empty()
            && let Some(title) = &report.doc_title
        {
            st.title = TextEdit::new(title.clone());
        }
        if st.lang.text.is_empty()
            && let Some(lang) = report
                .catalog_lang
                .as_deref()
                .filter(|l| validate_bcp47(l.trim()))
        {
            st.lang = TextEdit::new(lang);
        }
    }
    let plans_match = st.plans_key == Some(key);
    if !st.figure_alts.is_empty() || !st.figure_decorative.is_empty() || !st.crops.is_empty() {
        if plans_match {
            let plans = &st.plans;
            st.figure_alts.retain(|k, _| plans.contains_key(k));
            st.figure_decorative.retain(|k| plans.contains_key(k));
            st.crops.retain_plans(plans);
        } else {
            let keys: HashSet<String> = report.figures_missing_alt.iter().map(figure_key).collect();
            st.figure_alts.retain(|k, _| keys.contains(k));
            st.figure_decorative.retain(|k| keys.contains(k));
            st.crops.retain(&keys);
        }
    }
    rebuild_findings_rows(s);
}

/// Poll the background check, its result and expiring hint pills. True when the view changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = clear_stale_repair(s);
    let mut msgs = Vec::new();
    if let Some(rx) = &s.edit.a11y.rx {
        while let Ok(msg) = rx.try_recv() {
            msgs.push(msg);
        }
    }
    let mut announcements: Vec<(String, rune::LiveRegion)> = Vec::new();
    for msg in msgs {
        if msg.job != s.edit.a11y.job {
            continue;
        }
        {
            let st = &mut s.edit.a11y;
            st.rx = None;
            st.job_key = None;
            st.cancel = None;
            st.checking_pages = 0;
        }
        changed = true;
        match msg.result {
            Ok(checked) => {
                if current_key(s) == Some(msg.key) {
                    let open = s.edit.a11y.open;
                    let pending = s
                        .edit
                        .a11y
                        .pending_repair
                        .take()
                        .filter(|p| p.key == msg.key);
                    let mut repair_announcement: Option<String> = None;
                    let mut check_announcement: Option<String> = None;
                    if let Some(p) = pending {
                        let PendingRepair {
                            before_fails,
                            before_fail_ids,
                            figure_fixes,
                            figure_details,
                            ..
                        } = p;
                        let fixed_ids: HashSet<String> = before_fail_ids
                            .into_iter()
                            .filter(|id| {
                                checked
                                    .report
                                    .checks
                                    .iter()
                                    .find(|c| &c.id == id)
                                    .is_some_and(|c| c.status == CheckStatus::Pass)
                            })
                            .collect();
                        let remaining = checked.report.fail_count;
                        let fixed = fixed_ids.len().max(before_fails.saturating_sub(remaining));
                        let pill_count = if fixed == 0 && figure_fixes > 0 {
                            figure_fixes
                        } else {
                            fixed
                        };
                        let st = &mut s.edit.a11y;
                        st.repaired_key = Some(msg.key);
                        // Avoid "Fixed 0 of 1 failing checks. 1 still fail." on partial figure
                        // fixes (e.g. 1 of 2 figures given alt text while figures-alt stays Fail).
                        st.before_fails = if !fixed_ids.is_empty() || remaining < before_fails {
                            Some(before_fails)
                        } else {
                            None
                        };
                        st.fixed_ids = fixed_ids;
                        st.undone_banner = false;
                        st.done_pill = Some((t::a11y_repaired(pill_count as u64), Instant::now()));
                        let repair_text = if fixed > 0 {
                            if remaining == 0 {
                                Some(t::a11y_head_repaired_all(fixed as u64))
                            } else {
                                let effective_before = before_fails.max(fixed + remaining);
                                Some(t::a11y_head_repaired(
                                    fixed as u64,
                                    effective_before as u64,
                                    remaining as u64,
                                ))
                            }
                        } else if figure_details.len() == 1 {
                            let (page, index, decorative) = figure_details[0];
                            Some(if decorative {
                                t::a11y_figure_decorative_saved(page as u64, index as u64)
                            } else {
                                t::a11y_figure_alt_saved(page as u64, index as u64)
                            })
                        } else if !figure_details.is_empty() || pill_count > 0 {
                            Some(t::a11y_repaired(pill_count as u64))
                        } else {
                            None
                        };
                        repair_announcement = repair_text;
                        if repair_announcement.is_none() && open {
                            check_announcement = Some(check_summary(&checked.report));
                        }
                    } else if open {
                        check_announcement = Some(check_summary(&checked.report));
                    }
                    {
                        let st = &mut s.edit.a11y;
                        st.check_failed = false;
                        st.check_error = None;
                        st.report_ver = st.report_ver.wrapping_add(1);
                        st.cached = Some((msg.key.0, msg.key.1, Arc::new(checked.report)));
                        // The edit behind a new report may have moved, turned or replaced what a
                        // figure key shows (a page deleted before it), so its crops go with the
                        // last report's plans, and any crop under way.
                        if st.plans_key != Some(msg.key) {
                            st.crops.clear();
                        }
                        st.plans = checked.plans;
                        st.plans_key = Some(msg.key);
                        reset_crops_window(st);
                        cancel_crop(st);
                    }
                    sync_draft(s);
                    pump_crops(s);
                    if let Some(text) = repair_announcement {
                        announcements.push((text, rune::LiveRegion::Polite));
                    } else if let Some(text) = check_announcement {
                        announcements.push((text, rune::LiveRegion::Polite));
                    }
                }
            }
            Err(e) => {
                tracing::warn!("accessibility check failed: {e}");
                if current_key(s) == Some(msg.key) {
                    let open = s.edit.a11y.open;
                    let st = &mut s.edit.a11y;
                    st.pending_repair = None;
                    st.check_failed = true;
                    st.check_error = Some(e);
                    if open {
                        announcements.push((
                            t::a11y_check_failed_title().to_string(),
                            rune::LiveRegion::Assertive,
                        ));
                    }
                }
            }
        }
    }
    for (text, how) in announcements {
        tx.announce(text, how);
    }
    if !(s.edit.a11y.open && s.edit.a11y.pane == Pane::Repair)
        && (s.edit.a11y.crop_job.is_some()
            || !s.edit.a11y.crops.near.is_empty()
            || !s.edit.a11y.crops.shown.is_empty()
            || s.edit.a11y.visible_figures.is_some()
            || s.edit.a11y.crops_synced_key.is_some())
    {
        // The Repair pane's tiles are gone, so none is in view.
        let st = &mut s.edit.a11y;
        reset_crops_window(st);
        st.crops.leave_all();
        cancel_crop(st);
    }
    changed |= poll_crops(s);
    let now = Instant::now();
    let st = &mut s.edit.a11y;
    if st.done_pill.as_ref().is_some_and(|(_, at)| now >= *at + PILL_LIFE) {
        st.done_pill = None;
        changed = true;
    }
    if st.jump_pill.as_ref().is_some_and(|(_, at)| now >= *at + PILL_LIFE) {
        st.jump_pill = None;
        changed = true;
    }
    if s.edit.a11y.open
        && s.edit.a11y.rx.is_none()
        && !s.edit.a11y.check_failed
        && cached_for(s).is_none()
    {
        ensure_cached(s);
    }
    changed
}

// ---- Report helpers ----

fn status_of(report: &StandardsReport, id: &str) -> Option<CheckStatus> {
    report.checks.iter().find(|c| c.id == id).map(|c| c.status)
}

fn pass_color(k: &Kit) -> Color {
    if k.dark {
        Color::srgb(0x34d399)
    } else {
        Color::srgb(0x047857)
    }
}

fn warn_color(k: &Kit) -> Color {
    if k.dark {
        k.c.warning.fg
    } else {
        Color::srgb(0x92400e)
    }
}

fn fail_color(k: &Kit) -> Color {
    k.c.danger.fg
}

fn status_glyph(status: CheckStatus, k: &Kit) -> El {
    let glyph = match status {
        CheckStatus::Pass => icon(&ic::CHECK_SMALL, 16.0).color(pass_color(k)),
        CheckStatus::Fail => icon(&ic::CIRCLE_EXCLAMATION, 16.0).color(fail_color(k)),
        CheckStatus::Warn => icon(&TRIANGLE_EXCLAMATION, 16.0).color(warn_color(k)),
        CheckStatus::Review => icon(&ic::OUTLINE_EYE, 16.0).color(k.c.icon_muted),
        CheckStatus::Info | CheckStatus::NotApplicable => {
            icon(&ic::MINUS, 16.0).color(k.c.text_base)
        }
    };
    glyph.a11y_hidden()
}

/// The localized word for a check's status, exposed to assistive technology on every check row.
fn status_label(status: CheckStatus) -> String {
    match status {
        CheckStatus::Pass => t::a11y_status_pass().to_string(),
        CheckStatus::Fail => t::a11y_status_fail().to_string(),
        CheckStatus::Warn => t::a11y_status_warn().to_string(),
        CheckStatus::Info => t::a11y_status_info().to_string(),
        CheckStatus::NotApplicable => t::a11y_status_not_applicable().to_string(),
        CheckStatus::Review => t::a11y_needs_person().to_string(),
    }
}

fn section_title(section: CheckSection) -> &'static str {
    match section {
        CheckSection::Claims => t::a11y_sec_claims(),
        CheckSection::DocumentMetadata => t::a11y_sec_doc(),
        CheckSection::FontsText => t::a11y_sec_fonts(),
        CheckSection::Structure => t::a11y_sec_structure(),
        CheckSection::NeedsPerson => t::a11y_sec_person(),
    }
}

/// Claim text and scoped failure count for the Findings banner. PDF/A-*B and PDF/A-*U files do
/// not require PDF/UA tagging, so only PDF/A-relevant check failures are attributed to them.
fn claim_banner_fails(report: &StandardsReport) -> Option<(usize, String)> {
    if let Some(ua) = report.claims.pdfua.as_deref() {
        return Some((report.fail_count, ua.to_string()));
    }
    let a = report.claims.pdfa.as_deref()?;
    let label = if a.starts_with("PDF/A") {
        a.to_string()
    } else {
        format!("PDF/A-{a}")
    };
    if a.ends_with('A') || a.ends_with('a') {
        return Some((report.fail_count, label));
    }
    let check_unicode = a.ends_with('U') || a.ends_with('u');
    let xmp_required_for_pdfa = !report.claims.xmp_present || report.doc_title.is_some();
    let pdfa_fails = report
        .checks
        .iter()
        .filter(|c| {
            c.status == CheckStatus::Fail
                && (matches!(
                    c.id.as_str(),
                    "output-intent"
                        | "fonts-embedded"
                        | "pdfa-no-encryption"
                        | "pdfa-no-javascript"
                ) || (xmp_required_for_pdfa && c.id == "xmp-metadata")
                    || (check_unicode && c.id == "fonts-tounicode"))
        })
        .count();
    (pdfa_fails > 0).then_some((pdfa_fails, label))
}

fn summary_with_warns(base: String, warn: usize) -> String {
    if warn > 0 {
        format!("{base} · {}", t::a11y_sec_warns(warn as u64))
    } else {
        base
    }
}

fn check_summary(report: &StandardsReport) -> String {
    let base = if report.fail_count > 0 {
        match claim_banner_fails(report) {
            Some((claim_fails, claim)) => t::a11y_head_claim_fails(claim_fails as u64, claim),
            None => t::a11y_head_fails(report.fail_count as u64, report.review_count as u64),
        }
    } else {
        t::a11y_head_all_pass(report.pass_count as u64, report.review_count as u64)
    };
    summary_with_warns(base, report.warn_count)
}

fn title_needed(report: &StandardsReport) -> bool {
    matches!(status_of(report, "document-title"), Some(CheckStatus::Fail))
}

fn lang_needed(report: &StandardsReport) -> bool {
    matches!(
        status_of(report, "document-language"),
        Some(CheckStatus::Fail | CheckStatus::Warn)
    )
}

/// Whether the report has a document title that auto-repair can also write into XMP.
fn has_doc_title(report: &StandardsReport) -> bool {
    !report
        .doc_title
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
}

fn auto_check_count(report: &StandardsReport, enabled: bool) -> usize {
    if !enabled {
        return 0;
    }
    let title = has_doc_title(report);
    report
        .checks
        .iter()
        .filter(|c| {
            c.auto_fixable
                && c.status == CheckStatus::Fail
                && (title || c.id != "xmp-metadata")
        })
        .count()
}

fn guided_issue_count(report: &StandardsReport) -> usize {
    usize::from(title_needed(report))
        + usize::from(lang_needed(report))
        + report.figures_missing_alt.len()
}

fn auto_changes(report: &StandardsReport) -> Vec<String> {
    let mut out = Vec::new();
    if !report.tagged_marked {
        out.push(t::a11y_chg_mark_tagged().to_string());
    }
    if !report.display_doc_title {
        out.push(t::a11y_chg_display_title().to_string());
    }
    if !report.pages_bad_tabs.is_empty() {
        out.push(t::a11y_chg_tabs(report.pages_bad_tabs.len() as u64));
    }
    if has_doc_title(report)
        && (!report.claims.xmp_present
            || !matches!(status_of(report, "xmp-metadata"), Some(CheckStatus::Pass)))
    {
        out.push(t::a11y_chg_xmp().to_string());
    }
    if !report.has_struct_tree {
        out.push(t::a11y_chg_build_tree().to_string());
    } else if report.orphan_mcid_count > 0
        || matches!(status_of(report, "parent-tree"), Some(CheckStatus::Fail))
        || report.untagged_text_runs > 0
        || report.untagged_artifact_ops > 0
        || report.skipped_heading_count > 0
        || report.links_unlinked > 0
        || report.forms_unlinked > 0
    {
        out.push(t::a11y_chg_repair_tree().to_string());
    }
    if report.untagged_text_runs > 0 {
        out.push(t::a11y_chg_tag_text(report.untagged_text_runs as u64));
    }
    if report.untagged_artifact_ops > 0 {
        out.push(t::a11y_chg_artifacts(report.untagged_artifact_ops as u64));
    }
    if report.links_unlinked > 0 || report.forms_unlinked > 0 {
        out.push(t::a11y_chg_link_annots(
            report.links_unlinked as u64,
            report.forms_unlinked as u64,
        ));
    }
    if report.skipped_heading_count > 0 {
        out.push(t::a11y_chg_headings(report.skipped_heading_count as u64));
    }
    out
}

fn has_anything_to_repair(report: &StandardsReport) -> bool {
    !auto_changes(report).is_empty()
        || title_needed(report)
        || lang_needed(report)
        || !report.figures_missing_alt.is_empty()
}

fn heading_one(report: &StandardsReport) -> Option<String> {
    report
        .headings
        .iter()
        .find(|h| h.level == 1 && !h.text.trim().is_empty())
        .map(|h| h.text.trim().to_string())
}

fn is_common_lang(tag: &str) -> bool {
    let primary = tag.split('-').next().unwrap_or(tag);
    reader_i18n::Language::all().any(|l| {
        l.tag()
            .split('-')
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case(primary))
    })
}

fn alt_for(s: &App, key: &str) -> String {
    s.edit
        .a11y
        .figure_alts
        .get(key)
        .map(|e| e.text.trim().to_string())
        .unwrap_or_default()
}

/// Flatten the Findings pane's sections, checks, expanded instances and "Show all" buttons into
/// virtual rows, precomputing each section's total and failing counts.
fn build_findings_rows(
    report: &StandardsReport,
    expanded: &HashSet<String>,
    show_all: &HashSet<String>,
) -> Vec<FindingRow> {
    let mut by_section: [Vec<usize>; 5] = Default::default();
    for (i, ch) in report.checks.iter().enumerate() {
        let slot = match ch.section {
            CheckSection::Claims => 0,
            CheckSection::DocumentMetadata => 1,
            CheckSection::FontsText => 2,
            CheckSection::Structure => 3,
            CheckSection::NeedsPerson => 4,
        };
        by_section[slot].push(i);
    }
    let mut rows = Vec::new();
    for (section, indices) in [
        CheckSection::Claims,
        CheckSection::DocumentMetadata,
        CheckSection::FontsText,
        CheckSection::Structure,
        CheckSection::NeedsPerson,
    ]
    .into_iter()
    .zip(by_section)
    {
        if indices.is_empty() {
            continue;
        }
        let total = indices.len();
        let fail = indices
            .iter()
            .filter(|&&i| report.checks[i].status == CheckStatus::Fail)
            .count();
        let warn = indices
            .iter()
            .filter(|&&i| report.checks[i].status == CheckStatus::Warn)
            .count();
        let show_summary = !matches!(section, CheckSection::Claims | CheckSection::NeedsPerson);
        rows.push(FindingRow::SectionHeader { section, total, fail, warn, show_summary });
        if section == CheckSection::Claims {
            rows.push(FindingRow::ClaimsNote);
        }
        for idx in indices {
            let ch = &report.checks[idx];
            rows.push(FindingRow::Check(idx));
            if expanded.contains(&ch.id) && !ch.instances.is_empty() {
                let all = show_all.contains(&ch.id);
                let limit = if all {
                    ch.instances.len()
                } else {
                    ch.instances.len().min(INSTANCE_PREVIEW)
                };
                let has_show_all = !all && ch.instances.len() > INSTANCE_PREVIEW;
                for inst_idx in 0..limit {
                    rows.push(FindingRow::Instance {
                        check_idx: idx,
                        inst_idx,
                        is_last: inst_idx + 1 == limit && !has_show_all,
                    });
                }
                if has_show_all {
                    rows.push(FindingRow::ShowAll { check_idx: idx, total: ch.instances.len() });
                }
            }
        }
    }
    rows
}

/// Rebuild the cached flattened Findings rows for the active tab's report and expansion state.
fn rebuild_findings_rows(s: &mut App) {
    let key = current_key(s);
    let report = s.edit.a11y.cached.as_ref().and_then(|(id, mark, rep)| {
        key.filter(|k| *k == (*id, *mark)).map(|k| (k, Arc::clone(rep)))
    });
    let Some((key, rep)) = report else {
        s.edit.a11y.findings_rows = None;
        return;
    };
    let st = &mut s.edit.a11y;
    let matches_existing = st.findings_rows.as_ref().is_some_and(|(meta, _)| {
        meta.matches(
            Some(key),
            rep.checks.len(),
            st.report_ver,
            st.findings_ver,
            st.expanded.len(),
            st.show_all.len(),
        )
    });
    if matches_existing {
        return;
    }
    let rows = build_findings_rows(&rep, &st.expanded, &st.show_all);
    let meta = FindingsMeta {
        key,
        checks_len: rep.checks.len(),
        report_ver: st.report_ver,
        findings_ver: st.findings_ver,
        expanded_len: st.expanded.len(),
        show_all_len: st.show_all.len(),
    };
    st.findings_rows = Some((meta, Arc::new(rows)));
}

/// How many fixes the current draft would apply.
fn fix_count(st: &State, report: &StandardsReport) -> usize {
    let mut n = auto_check_count(report, st.auto_fix);
    let title = !st.title.text.trim().is_empty();
    if title_needed(report) && title {
        n += 1;
    }
    // Guided title input also writes the XMP title, flipping xmp-metadata when the PDF had none.
    if title
        && !has_doc_title(report)
        && matches!(status_of(report, "xmp-metadata"), Some(CheckStatus::Fail))
    {
        n += 1;
    }
    if lang_needed(report) {
        let tag = st.lang.text.trim();
        if !tag.is_empty() && validate_bcp47(tag) {
            n += 1;
        }
    }
    if st.figure_alts.is_empty() && st.figure_decorative.is_empty() {
        return n;
    }
    let cached_key = st.cached.as_ref().map(|(id, mark, _)| (*id, *mark));
    if st.plans_key.is_some()
        && st.plans_key == cached_key
        && st.plans.len() == report.figures_missing_alt.len()
    {
        for key in &st.figure_decorative {
            if st.plans.contains_key(key) {
                n += 1;
            }
        }
        for (key, edit) in &st.figure_alts {
            if !edit.text.trim().is_empty()
                && !st.figure_decorative.contains(key)
                && st.plans.contains_key(key)
            {
                n += 1;
            }
        }
        return n;
    }
    for f in &report.figures_missing_alt {
        let key = figure_key(f);
        let alt = st
            .figure_alts
            .get(&key)
            .is_some_and(|e| !e.text.trim().is_empty());
        if st.figure_decorative.contains(&key) || alt {
            n += 1;
        }
    }
    n
}

// ---- Actions ----

fn dismiss_error(s: &mut App) {
    s.edit.a11y.error = None;
}

fn clear_error(s: &mut App, _tx: &mut Tx) {
    s.edit.a11y.error = None;
}

fn jump_to(s: &mut App, page: usize, item: String, tx: &mut Tx) {
    let total = s
        .tab()
        .and_then(|t| t.doc.as_ref().map(|d| d.page_count()))
        .unwrap_or(0);
    if total == 0 {
        return;
    }
    let page = page.min(total.saturating_sub(1));
    close(s);
    crate::nav::jump(s, |s| s.go_to_page(page, None));
    {
        let st = &mut s.edit.a11y;
        st.done_pill = None;
        st.jump_pill = Some((
            t::a11y_jump_pill((page + 1) as u64, item),
            Instant::now(),
        ));
    }
    tx.focus_when_shown("a11y-pill-back", false);
}

fn lang_input_invalid(st: &State, report: &StandardsReport) -> bool {
    if !lang_needed(report) {
        return false;
    }
    let tag = st.lang.text.trim();
    !tag.is_empty() && !validate_bcp47(tag)
}

fn undo_repair(s: &mut App, tx: &mut Tx) {
    if clear_stale_repair(s) || !super::can_undo(s) {
        return;
    }
    super::undo(s);
    {
        let st = &mut s.edit.a11y;
        if let Some(old) = st.cancel.take() {
            old.cancel();
        }
        st.rx = None;
        st.job_key = None;
        st.pending_repair = None;
        st.repaired_key = None;
        st.before_fails = None;
        st.fixed_ids.clear();
        st.undone_banner = true;
        st.done_pill = None;
        st.jump_pill = None;
        st.error = None;
    }
    tx.announce(t::a11y_head_undone(), rune::LiveRegion::Polite);
    ensure_cached(s);
}

fn apply(s: &mut App, tx: &mut Tx) {
    let Some(report) = cached_arc(s) else { return };
    if !report.modify_permitted || lang_input_invalid(&s.edit.a11y, &report) {
        return;
    }
    let (auto_fix, title_text, lang_text) = {
        let st = &s.edit.a11y;
        (
            st.auto_fix,
            st.title.text.trim().to_string(),
            st.lang.text.trim().to_string(),
        )
    };
    let mut spec_title = None;
    let mut spec_lang = None;
    if title_needed(&report) && !title_text.is_empty() {
        spec_title = Some(title_text);
    }
    if lang_needed(&report) && !lang_text.is_empty() {
        spec_lang = Some(lang_text);
    }
    let mut figures = Vec::new();
    let mut figure_details = Vec::new();
    for f in &report.figures_missing_alt {
        let key = figure_key(f);
        let page = f.page.saturating_sub(1);
        if s.edit.a11y.figure_decorative.contains(&key) {
            figures.push(FigureFix {
                page,
                index: f.index,
                elem_ref: f.elem_ref.clone(),
                fix: FigureAltFix::Decorative,
            });
            figure_details.push((f.page, f.display_index.max(1), true));
        } else {
            let alt = alt_for(s, &key);
            if !alt.is_empty() {
                figures.push(FigureFix {
                    page,
                    index: f.index,
                    elem_ref: f.elem_ref.clone(),
                    fix: FigureAltFix::Text(alt),
                });
                figure_details.push((f.page, f.display_index.max(1), false));
            }
        }
    }
    if !auto_fix && spec_title.is_none() && spec_lang.is_none() && figures.is_empty() {
        return;
    }
    let mut before_fail_ids: HashSet<String> = report
        .checks
        .iter()
        .filter(|c| c.status == CheckStatus::Fail)
        .map(|c| c.id.clone())
        .collect();
    // If the user explicitly filled guided Language while document-language was Warn (partial
    // element coverage), include it so its Warn -> Pass flip counts cleanly.
    let lang_warn_guided = spec_lang.is_some()
        && matches!(status_of(&report, "document-language"), Some(CheckStatus::Warn));
    if lang_warn_guided {
        before_fail_ids.insert("document-language".to_string());
    }
    let before_fails = report.fail_count + usize::from(lang_warn_guided);
    let figure_fixes = figures.len();
    let spec = AccessibilityRepairSpec {
        auto_fix,
        title: spec_title,
        lang: spec_lang,
        figures,
    };
    match super::apply(s, Op::RepairAccessibility { spec }) {
        Some(OpResult::Count(_)) | Some(_) => {
            let new_key = current_key(s);
            {
                let st = &mut s.edit.a11y;
                if let Some(old) = st.cancel.take() {
                    old.cancel();
                }
                st.rx = None;
                st.job_key = None;
                st.repaired_key = None;
                st.before_fails = None;
                st.fixed_ids.clear();
                st.undone_banner = false;
                st.pane = Pane::Findings;
                st.error = None;
                st.jump_pill = None;
                st.done_pill = None;
                st.pending_repair = new_key.map(|key| PendingRepair {
                    key,
                    before_fails,
                    before_fail_ids,
                    figure_fixes,
                    figure_details,
                });
            }
            ensure_cached(s);
            tx.focus_when_shown("a11y-pane", false);
        }
        None => {
            let st = &mut s.edit.a11y;
            st.error = Some(t::a11y_repair_failed().to_string());
            tx.announce(t::a11y_repair_failed(), rune::LiveRegion::Assertive);
        }
    }
}

// ---- UI ----

fn actions(_k: &Kit) -> El {
    row().w_full().padding(16.0).gap(8.0).justify_end()
}

fn close_button(k: &Kit) -> El {
    Button::new(t::close())
        .variant(ButtonVariant::Submit)
        .on_press(close)
        .build(k)
        .key("a11y-close")
}

fn tag(words: String, ink: Color, k: &Kit) -> El {
    el()
        .px(6.0)
        .py(2.0)
        .radius(k.radius.sm)
        .fill(k.c.layer_02)
        .child(text(words).font(k.ty.small_medium).color(ink))
}

fn section_header(
    section: CheckSection,
    total: usize,
    fail: usize,
    warn: usize,
    k: &Kit,
    show_summary: bool,
) -> El {
    let mut header = row()
        .w_full()
        .pt(if section == CheckSection::Claims { 0.0 } else { 8.0 })
        .pb(2.0)
        .gap(8.0)
        .items_center()
        .child(
            text(section_title(section))
                .font(k.ty.small_medium)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(0.0)
                .role("heading")
                .level(2),
        );
    if show_summary && total > 0 {
        let summary = if fail > 0 {
            t::a11y_sec_fails(fail as u64, total as u64)
        } else if warn > 0 {
            t::a11y_sec_warns(warn as u64)
        } else {
            t::a11y_sec_all_pass(total as u64)
        };
        header = header.child(
            text(summary)
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted)
                .shrink(),
        );
    }
    header
}

fn claim_value(check: &StandardCheck) -> Option<String> {
    match check.id.as_str() {
        "pdfa-claim" | "pdfua-claim" => {
            if check.status == CheckStatus::Info {
                Some(t::a11y_claimed(&check.value))
            } else {
                Some(t::a11y_not_claimed().to_string())
            }
        }
        _ => None,
    }
}

fn check_row(s: &App, k: &Kit, check: &StandardCheck, expanded: bool) -> El {
    let c = &k.c;
    let repaired_here =
        s.edit.a11y.repaired_key.is_some() && s.edit.a11y.repaired_key == current_key(s);
    let fixed = repaired_here
        && check.status == CheckStatus::Pass
        && s.edit.a11y.fixed_ids.contains(&check.id);
    let has_instances = !check.instances.is_empty();
    let id = check.id.clone();
    let status = status_label(check.status);
    let label = format!("{}: {}", check.title, status);
    let mut details = Vec::new();
    if !check.rule.is_empty() {
        details.push(check.rule.clone());
    }
    if let Some(value) = claim_value(check) {
        details.push(value);
    }
    if fixed {
        details.push(t::a11y_fixed_now().to_string());
    }
    let description = details.join(" · ");
    let mut line = row()
        .w_full()
        .min_h(CHECK_ROW_H)
        .gap(10.0)
        .items_center()
        .children(Some(if check.section == CheckSection::Claims {
            // Keep the same 16 pt leading slot as status rows so Claim titles align.
            el().w(16.0).h(16.0).a11y_hidden()
        } else {
            status_glyph(check.status, k)
        }))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .a11y_hidden()
                .child(
                    text(check.title.clone())
                        .font(k.ty.ui)
                        .color(c.text_base)
                        .wrap()
                        .key(format!("a11y-check-title-{}", check.id)),
                )
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .children((!check.rule.is_empty()).then(|| {
                            text(check.rule.as_str())
                                .font(k.ty.small.features(chrome::TNUM))
                                .color(c.text_muted)
                                .shrink()
                        }))
                        .children(claim_value(check).map(|v| {
                            text(v)
                                .font(k.ty.small.features(chrome::TNUM))
                                .color(c.text_muted)
                                .truncate()
                                .min_w(0.0)
                        })),
                ),
        )
        .children(
            fixed.then(|| {
                tag(t::a11y_fixed_now().to_string(), pass_color(k), k).a11y_hidden()
            }),
        )
        .children((check.status == CheckStatus::Review).then(|| {
            tag(t::a11y_needs_person().to_string(), c.text_muted, k).a11y_hidden()
        }))
        .children(has_instances.then(|| {
            icon(
                if expanded {
                    &ic::OUTLINE_CHEVRON_DOWN
                } else {
                    &ic::OUTLINE_CHEVRON_RIGHT
                },
                14.0,
            )
            .color(c.icon_muted)
            .a11y_hidden()
        }));
    if has_instances {
        let id2 = id.clone();
        line = line
            .role("button")
            .label(label)
            .focusable(true)
            .expanded(expanded)
            .press_on_return()
            .focus_ring(2.0, -1.0, c.border_focus)
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                {
                    let st = &mut s.edit.a11y;
                    if !st.expanded.remove(&id2) {
                        st.expanded.insert(id2.clone());
                    } else {
                        st.show_all.remove(&id2);
                    }
                    st.findings_ver = st.findings_ver.wrapping_add(1);
                }
                rebuild_findings_rows(s);
            });
    } else {
        line = line.role("group").label(label);
    }
    if !description.is_empty() {
        line = line.description(description);
    }
    line
}

fn instance_row(k: &Kit, check: &StandardCheck, idx: usize, is_last: bool) -> El {
    let inst = &check.instances[idx];
    let page = inst.page;
    let item = check.title.clone();
    let mut row_el = row()
        .w_full()
        .min_h(28.0)
        .pl(26.0)
        .pb(if is_last { 6.0 } else { 2.0 })
        .gap(8.0)
        .center_y()
        .child(
            text(inst.label.clone())
                .font(k.ty.small)
                .color(k.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(detail) = inst.detail.as_deref().filter(|d| !d.trim().is_empty()) {
        row_el = row_el.child(
            text(detail.to_string())
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted)
                .truncate()
                .shrink(),
        );
    }
    if page > 0 {
        let go_page = page;
        row_el = row_el.child(
            Button::new(t::a11y_go_to_page(page as u64))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    jump_to(s, go_page.saturating_sub(1), item.clone(), tx)
                })
                .build(k)
                .hit_slop_xy(4.0, 2.0)
                .key(format!("a11y-goto-{}-{idx}", check.id)),
        );
    }
    row_el
}

fn show_all_row(k: &Kit, check: &StandardCheck, total: usize) -> El {
    let id = check.id.clone();
    Button::new(t::a11y_show_all(total as u64))
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            s.edit.a11y.show_all.insert(id.clone());
            s.edit.a11y.findings_ver = s.edit.a11y.findings_ver.wrapping_add(1);
            rebuild_findings_rows(s);
            tx.focus_when_shown(format!("a11y-check-{}", id), false);
        })
        .build(k)
        .hit_slop_xy(4.0, 2.0)
        .ml(26.0)
}

fn section_row_key(section: CheckSection) -> &'static str {
    match section {
        CheckSection::Claims => "a11y-section-claims",
        CheckSection::DocumentMetadata => "a11y-section-doc",
        CheckSection::FontsText => "a11y-section-fonts",
        CheckSection::Structure => "a11y-section-structure",
        CheckSection::NeedsPerson => "a11y-section-person",
    }
}

fn finding_row(s: &App, k: &Kit, report: &StandardsReport, row: FindingRow) -> El {
    match row {
        FindingRow::SectionHeader { section, total, fail, warn, show_summary } => {
            section_header(section, total, fail, warn, k, show_summary)
        }
        FindingRow::ClaimsNote => text(t::a11y_claims_note())
            .font(k.ty.small)
            .color(k.c.text_muted)
            .wrap()
            .w_full()
            .pb(4.0),
        FindingRow::Check(check_idx) => {
            let Some(check) = report.checks.get(check_idx) else { return el() };
            let expanded = s.edit.a11y.expanded.contains(&check.id);
            check_row(s, k, check, expanded)
        }
        FindingRow::Instance { check_idx, inst_idx, is_last } => {
            let Some(check) = report.checks.get(check_idx) else { return el() };
            if inst_idx >= check.instances.len() {
                return el();
            }
            instance_row(k, check, inst_idx, is_last)
        }
        FindingRow::ShowAll { check_idx, total } => {
            let Some(check) = report.checks.get(check_idx) else { return el() };
            show_all_row(k, check, total)
        }
    }
}

fn finding_row_height(rows: &[FindingRow], i: usize) -> Option<f32> {
    match rows.get(i)? {
        FindingRow::SectionHeader { section, .. } => {
            Some(if *section == CheckSection::Claims { 22.0 } else { 30.0 })
        }
        FindingRow::ClaimsNote => Some(22.0),
        FindingRow::Check(_) => Some(CHECK_ROW_H),
        FindingRow::Instance { is_last, .. } => {
            Some(28.0 + if *is_last { 6.0 } else { 2.0 })
        }
        FindingRow::ShowAll { .. } => Some(32.0),
    }
}
fn filled_checking(s: &App, k: &Kit) -> El {
    let pages = s
        .tab()
        .and_then(|t| t.doc.as_ref().map(|d| d.page_count()))
        .unwrap_or(0);
    col()
        .w_full()
        .pt(24.0)
        .gap(8.0)
        .items_center()
        .role("status")
        .child(
            text(t::a11y_checking_pages(pages as u64))
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .align(Align::Center),
        )
}

fn check_failed_state(k: &Kit) -> El {
    let c = &k.c;
    col()
        .w_full()
        .pt(20.0)
        .gap(8.0)
        .items_center()
        .role("alert")
        .child(
            el()
                .size(44.0, 44.0)
                .radius(12.0)
                .fill(c.layer_02)
                .center()
                .a11y_hidden()
                .child(icon(&ic::CIRCLE_EXCLAMATION, 22.0).color(c.icon_base)),
        )
        .child(
            text(t::a11y_check_failed_title())
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .align(Align::Center),
        )
        .child(
            text(t::a11y_check_failed_about())
                .font(k.ty.small)
                .color(c.text_muted)
                .wrap()
                .align(Align::Center)
                .max_w(360.0),
        )
        .child(el().pt(8.0).child(
            Button::new(t::a11y_check_again())
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    s.edit.a11y.check_failed = false;
                    ensure_cached(s);
                })
                .build(k)
                .key("a11y-check-again"),
        ))
}

fn pane_head(s: &App, k: &Kit, report: Option<&StandardsReport>) -> El {
    let c = &k.c;
    let st = &s.edit.a11y;
    let mut head = row()
        .key("a11y-head")
        .w_full()
        .h(HEAD_H)
        .gap(8.0)
        .items_center()
        .min_w(0.0);
    match st.pane {
        Pane::Findings => {
            if let Some(rep) = report {
                let repaired_here =
                    st.repaired_key.is_some() && st.repaired_key == current_key(s);
                if let Some(before) = st.before_fails
                    && repaired_here
                    && !st.undone_banner
                {
                    let fixed = st.fixed_ids.len();
                    let effective_before = before.max(fixed + rep.fail_count);
                    let words = if rep.fail_count == 0 {
                        t::a11y_head_repaired_all(fixed as u64)
                    } else {
                        t::a11y_head_repaired(
                            fixed as u64,
                            effective_before as u64,
                            rep.fail_count as u64,
                        )
                    };
                    head = head
                        .child(
                            text(words)
                                .font(k.ty.small_medium)
                                .color(c.text_base)
                                .wrap()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            Button::new(t::undo())
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(|s: &mut App, tx: &mut Tx| undo_repair(s, tx))
                                .build(k)
                                .hit_slop_xy(4.0, 2.0)
                                .key("a11y-head-undo"),
                        );
                } else if st.undone_banner {
                    head = head.child(
                        text(t::a11y_head_undone())
                            .font(k.ty.small_medium)
                            .color(c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                } else if rep.fail_count > 0 {
                    let words = match claim_banner_fails(rep) {
                        Some((claim_fails, claim)) => {
                            t::a11y_head_claim_fails(claim_fails as u64, claim)
                        }
                        None => t::a11y_head_fails(
                            rep.fail_count as u64,
                            rep.review_count as u64,
                        ),
                    };
                    let words = summary_with_warns(words, rep.warn_count);
                    head = head.child(
                        text(words)
                            .font(k.ty.small_medium)
                            .color(c.text_base)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                } else {
                    let words = summary_with_warns(
                        t::a11y_head_all_pass(
                            rep.pass_count as u64,
                            rep.review_count as u64,
                        ),
                        rep.warn_count,
                    );
                    head = head.child(
                        text(words)
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                    );
                }
            } else if st.check_failed {
                head = head.child(
                    text(t::a11y_check_failed_title())
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                );
            } else {
                let pages = s
                    .tab()
                    .and_then(|t| t.doc.as_ref().map(|d| d.page_count()))
                    .unwrap_or(st.checking_pages);
                head = head.child(
                    text(t::a11y_checking_pages(pages as u64))
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                );
            }
        }
        Pane::Repair => {
            if let Some(rep) = report {
                let auto = auto_check_count(rep, st.auto_fix);
                let guided = guided_issue_count(rep);
                head = head.child(
                    text(t::a11y_repair_head(auto as u64, guided as u64))
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                );
            } else if st.check_failed {
                head = head.child(
                    text(t::a11y_check_failed_title())
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                );
            } else {
                head = head.child(
                    text(t::a11y_checking())
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                );
            }
        }
    }
    head
}

fn findings_body(s: &App, k: &Kit, report: Option<&Arc<StandardsReport>>) -> El {
    let inner = match report {
        None if s.edit.a11y.check_failed => check_failed_state(k),
        None => filled_checking(s, k),
        Some(rep_arc) => {
            let rep = rep_arc.as_ref();
            let st = &s.edit.a11y;
            let key = current_key(s);
            let rows = st
                .findings_rows
                .as_ref()
                .filter(|(meta, _)| {
                    meta.matches(
                        key,
                        rep.checks.len(),
                        st.report_ver,
                        st.findings_ver,
                        st.expanded.len(),
                        st.show_all.len(),
                    )
                })
                .map(|(_, rows)| Arc::clone(rows))
                .unwrap_or_else(|| Arc::new(build_findings_rows(rep, &st.expanded, &st.show_all)));
            let n = rows.len();
            let dark = k.dark;
            let rows_key = Arc::clone(&rows);
            let rep_key = Arc::clone(rep_arc);
            let rows_build = Arc::clone(&rows);
            let rep_build = Arc::clone(rep_arc);
            let rows_height = Arc::clone(&rows);
            let version = (key, st.report_ver, st.findings_ver, n);
            col()
                .key("a11y-findings-list")
                .w_full()
                .gap(2.0)
                .growth(GrowthSpec::default())
                .virtual_rows_key_with(
                    n,
                    CHECK_ROW_H,
                    move |_: &App, i: usize, emit: &mut dyn FnMut(&str)| {
                        let Some(row) = rows_key.get(i).copied() else { return };
                        match row {
                            FindingRow::SectionHeader { section, .. } => {
                                emit(section_row_key(section));
                            }
                            FindingRow::ClaimsNote => emit("a11y-claims-note"),
                            FindingRow::Check(check_idx) => {
                                if let Some(ch) = rep_key.checks.get(check_idx) {
                                    let key = format!("a11y-check-{}", ch.id);
                                    emit(&key);
                                }
                            }
                            FindingRow::Instance { check_idx, inst_idx, .. } => {
                                if let Some(ch) = rep_key.checks.get(check_idx) {
                                    let key = format!("a11y-instance-{}-{inst_idx}", ch.id);
                                    emit(&key);
                                }
                            }
                            FindingRow::ShowAll { check_idx, .. } => {
                                if let Some(ch) = rep_key.checks.get(check_idx) {
                                    let key = format!("a11y-show-all-{}", ch.id);
                                    emit(&key);
                                }
                            }
                        }
                    },
                    move |s: &App, i: usize| {
                        let kk = chrome::kit(dark);
                        let Some(row) = rows_build.get(i).copied() else { return el() };
                        finding_row(s, kk, rep_build.as_ref(), row)
                    },
                )
                .virtual_row_heights(move |_: &App, i: usize| finding_row_height(&rows_height, i))
                .virtual_row_heights_version(version)
                .virtual_rows_version(version)
                .virtual_overscan(1.0, 0.5)
        }
    };
    col()
        .key("a11y-findings-body")
        .role("region")
        .label(t::a11y_pane_findings())
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .child(inner)
}
fn repair_empty_state(k: &Kit) -> El {
    let c = &k.c;
    col()
        .w_full()
        .min_h_frac(1.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .justify_center()
        .child(
            el()
                .size(44.0, 44.0)
                .radius(12.0)
                .fill(c.layer_02)
                .center()
                .a11y_hidden()
                .child(icon(&crate::tools::ACCESSIBILITY, 22.0).color(c.icon_base)),
        )
        .child(
            text(t::a11y_nothing_title())
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .align(Align::Center),
        )
        .child(
            text(t::a11y_nothing_about())
                .font(k.ty.small)
                .color(c.text_muted)
                .wrap()
                .align(Align::Center)
                .max_w(360.0),
        )
        .child(el().pt(8.0).child(
            Button::new(t::a11y_show_findings())
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    s.edit.a11y.pane = Pane::Findings;
                })
                .build(k)
                .key("a11y-show-findings"),
        ))
}

fn figure_row(
    s: &App,
    k: &Kit,
    f: &FigureMissingAlt,
    key: &str,
    alt_edit: Option<&TextEdit>,
    is_last: bool,
) -> El {
    let c = &k.c;
    let st = &s.edit.a11y;
    let empty = TextEdit::default();
    let alt_edit = alt_edit.unwrap_or(&empty);
    let label = t::a11y_figure_label(f.page as u64, f.display_index.max(1) as u64);
    let decorative = st.figure_decorative.contains(key);
    let alt_text = alt_edit.text.trim().to_string();
    let filename = s
        .tab()
        .and_then(|t| t.path.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let weak = !decorative && !alt_text.is_empty() && is_weak_alt(&alt_text, filename);
    // Keyed by tab too: another tab's figure of the same key mounts a tile of its own.
    let tab = st.draft_tab.unwrap_or_default();
    let mut tile = el()
        .key(format!("a11y-tile-{tab}-{key}"))
        .size(FIGURE_TILE, FIGURE_TILE)
        .radius(6.0)
        .fill(Color::WHITE)
        .border(1.0, c.border_base)
        .clip_soft(0.0)
        .center()
        .a11y_hidden();
    if let Some((px, w, h)) = st.crops.get(key) {
        let side = FIGURE_TILE;
        let scale = (side / w.max(1.0)).min(side / h.max(1.0));
        tile = tile.child(
            el()
                .size((w * scale).max(1.0), (h * scale).max(1.0))
                .pixels_fit(px, SurfaceFit::Fit),
        );
    } else {
        tile = tile.child(icon(&ic::PHOTO, 18.0).color(c.icon_faint));
    }

    let item = label.clone();
    let go_page = f.page;
    let head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(label.clone())
                .font(k.ty.small_medium)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new(t::a11y_go_to_page(f.page as u64))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    jump_to(s, go_page.saturating_sub(1), item.clone(), tx)
                })
                .build(k)
                .hit_slop_xy(4.0, 2.0)
                .key(format!("a11y-figure-goto-{key}")),
        );

    let field: El = if decorative {
        el()
            .h(48.0)
            .grow(1.0)
            .min_w(0.0)
            .center_y()
            .child(
                text(t::a11y_decorative_note())
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            )
    } else {
        let kk = key.to_string();
        let mut input = TextInput::new(alt_edit)
            .label(label.clone())
            .placeholder(t::a11y_figure_placeholder())
            .width(None)
            .height(48.0)
            .on_edit(move |s: &mut App| {
                s.edit
                    .a11y
                    .figure_alts
                    .entry(kk.clone())
                    .or_insert_with(|| TextEdit::new(""))
            })
            .on_change(clear_error)
            .on_submit(|s: &mut App, tx: &mut Tx| apply(s, tx));
        if weak {
            input = input.description(t::a11y_alt_weak());
        }
        input
            .build(k)
            .key(format!("a11y-alt-{key}"))
            .grow(1.0)
            .min_w(0.0)
    };
    let dec_key = key.to_string();
    let dec = Checkbox::new(decorative)
        .label(t::a11y_decorative())
        .description(label.clone())
        .on_toggle(move |s: &mut App| {
            let st = &mut s.edit.a11y;
            if !st.figure_decorative.remove(&dec_key) {
                st.figure_decorative.insert(dec_key.clone());
            }
            st.error = None;
        })
        .build(k)
        .key(format!("a11y-decorative-{key}"));
    let field_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(field)
        .child(dec);

    let warning_row = row()
        .key(format!("a11y-weak-{key}"))
        .w_full()
        .h(16.0)
        .items_center()
        .children(weak.then(|| {
            text(t::a11y_alt_weak())
                .font(k.ty.small)
                .color(warn_color(k))
                .truncate()
                .min_w(0.0)
                .role("status")
        }));

    row()
        .w_full()
        .min_h(FIGURE_ROW_H + if is_last { 0.0 } else { 8.0 })
        .pb(if is_last { 0.0 } else { 8.0 })
        .gap(12.0)
        .items_center()
        .child(tile)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(head)
                .child(field_row)
                .child(warning_row),
        )
}

fn repair_body(s: &App, k: &Kit, report: Option<&Arc<StandardsReport>>) -> El {
    let c = &k.c;
    let st = &s.edit.a11y;
    let inner = match report {
        None if st.check_failed => check_failed_state(k),
        None => col()
            .w_full()
            .pt(24.0)
            .gap(8.0)
            .items_center()
            .child(
                text(t::a11y_checking())
                    .font(k.ty.ui)
                    .color(c.text_muted)
                    .align(Align::Center),
            ),
        Some(rep_arc) if !has_anything_to_repair(rep_arc) => repair_empty_state(k),
        Some(rep_arc) => {
            let rep = rep_arc.as_ref();
            let changes = auto_changes(rep);
            let mut body = col().w_full().gap(14.0);
            if let Some(err) = &st.error {
                body = body.child(
                    chrome::inline_error("a11y-repair-error", err.clone(), k).w_full(),
                );
            }
            if !rep.modify_permitted {
                body = body.child(
                    chrome::inline_error(
                        "a11y-perms-blocked",
                        t::a11y_perms_blocked().to_string(),
                        k,
                    )
                    .w_full(),
                );
            }
            let signed = rep.signed
                || s.tab().and_then(|t| t.edit.editor.as_ref()).is_some_and(|e| {
                    reader_ops::edit::forms::certification(&e.doc).is_some()
                        || e.doc.signatures() > 0
                });
            if signed {
                body = body.child(
                    text(t::a11y_repair_signed_warn())
                        .font(k.ty.small)
                        .color(warn_color(k))
                        .wrap()
                        .w_full()
                        .key("a11y-signed-warn"),
                );
            }

            if !changes.is_empty() {
                let mut auto = col().w_full().gap(4.0).key("a11y-auto-section");
                auto = auto.child(
                    Checkbox::new(st.auto_fix)
                        .label(t::a11y_auto())
                        .on_toggle(|s: &mut App| {
                            let st = &mut s.edit.a11y;
                            st.auto_fix = !st.auto_fix;
                            st.error = None;
                        })
                        .build(k)
                        .key("a11y-auto"),
                );
                auto = auto.child(
                    text(t::a11y_auto_note())
                        .font(k.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .w_full()
                        .pl(24.0),
                );
                // ControlSize::Small buttons pad 10 pt inside; pull the row in so the
                // chevron lines up with the 24 pt description indent.
                auto = auto.child(
                    row().w_full().pl(14.0).child(
                        Button::new(t::a11y_what_changes(changes.len() as u64))
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .icon(if st.what_changes_open {
                                &ic::OUTLINE_CHEVRON_DOWN
                            } else {
                                &ic::OUTLINE_CHEVRON_RIGHT
                            })
                            .expanded(st.what_changes_open)
                            .on_press(|s: &mut App, _tx: &mut Tx| {
                                s.edit.a11y.what_changes_open = !s.edit.a11y.what_changes_open;
                            })
                            .build(k)
                            .hit_slop_xy(4.0, 2.0)
                            .key("a11y-what-changes"),
                    ),
                );
                if st.what_changes_open && st.auto_fix {
                    let mut list = col().w_full().gap(3.0).pl(24.0).key("a11y-changes-list");
                    for (i, change) in changes.iter().enumerate() {
                        list = list.child(
                            row()
                                .key(format!("a11y-change-{i}"))
                                .w_full()
                                .min_h(20.0)
                                .gap(6.0)
                                .items_center()
                                .child(icon(&ic::MINUS, 12.0).color(c.icon_muted).a11y_hidden())
                                .child(
                                    text(change.clone())
                                        .font(k.ty.small)
                                        .color(c.text_muted)
                                        .wrap()
                                        .grow(1.0)
                                        .min_w(0.0),
                                ),
                        );
                    }
                    auto = auto.child(list);
                }
                body = body.child(auto);
            }

            if title_needed(rep) {
                let h1 = heading_one(rep);
                let mut line = row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(
                        text(t::a11y_guided_title())
                            .font(k.ty.small)
                            .color(c.text_muted)
                            .w(148.0)
                            .role("heading")
                            .level(2),
                    )
                    .child(
                        TextInput::new(&st.title)
                            .label(t::a11y_guided_title())
                            .placeholder(t::a11y_title_placeholder())
                            .width(None)
                            .on_edit(|s: &mut App| &mut s.edit.a11y.title)
                            .on_change(clear_error)
                            .on_submit(|s: &mut App, tx: &mut Tx| apply(s, tx))
                            .build(k)
                            .key("a11y-title")
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if st.title.text.trim().is_empty()
                    && let Some(heading) = h1
                {
                    let fill = heading.clone();
                    line = line.child(
                        Button::new(t::a11y_use_heading(heading))
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut App, _tx: &mut Tx| {
                                s.edit.a11y.title = TextEdit::new(fill.clone());
                                s.edit.a11y.error = None;
                            })
                            .build(k)
                            .hit_slop_xy(4.0, 2.0)
                            .key("a11y-use-heading"),
                    );
                }
                body = body.child(line.key("a11y-title-row"));
            }

            if lang_needed(rep) {
                let tag = st.lang.text.trim().to_string();
                let invalid = !tag.is_empty() && !validate_bcp47(&tag);
                let note: Option<El> = if tag.is_empty() {
                    None
                } else if invalid {
                    Some(
                        chrome::inline_error("a11y-lang-err", t::a11y_lang_invalid(&tag), k)
                            .w_full()
                            .key("a11y-lang-err-row"),
                    )
                } else if !is_common_lang(&tag) {
                    Some(
                        text(t::a11y_lang_unknown())
                            .font(k.ty.small)
                            .color(c.text_muted)
                            .truncate()
                            .w_full()
                            .key("a11y-lang-note"),
                    )
                } else {
                    None
                };
                let line = row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(
                        text(t::a11y_guided_lang())
                            .font(k.ty.small)
                            .color(c.text_muted)
                            .w(148.0)
                            .role("heading")
                            .level(2),
                    )
                    .child(
                        TextInput::new(&st.lang)
                            .label(t::a11y_guided_lang())
                            .placeholder(t::a11y_lang_placeholder())
                            .width(None)
                            .invalid(invalid)
                            .on_edit(|s: &mut App| &mut s.edit.a11y.lang)
                            .on_change(clear_error)
                            .on_submit(|s: &mut App, tx: &mut Tx| apply(s, tx))
                            .build(k)
                            .key("a11y-lang")
                            .grow(1.0)
                            .min_w(0.0),
                    );
                let reserved = row()
                    .key("a11y-lang-line")
                    .w_full()
                    .h(18.0)
                    .pl(156.0)
                    .items_center()
                    .children(note);
                body = body.child(col().w_full().gap(4.0).child(line).child(reserved));
            }

            if !rep.figures_missing_alt.is_empty() {
                let fig_count = rep.figures_missing_alt.len();
                let dark = k.dark;
                let report_key = Arc::clone(rep_arc);
                let report_build = Arc::clone(rep_arc);
                let heading = text(t::a11y_figures_heading(fig_count as u64))
                    .font(k.ty.small_medium)
                    .color(c.text_base)
                    .pt(4.0)
                    .key("a11y-figures-heading")
                    .role("heading")
                    .level(2);
                let list = col()
                    .key(format!("a11y-figures-list-{}", st.figures_list_gen))
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows_key_with(
                        fig_count,
                        FIGURE_ROW_H + 8.0,
                        move |_: &App, i: usize, emit: &mut dyn FnMut(&str)| {
                            let Some(f) = report_key.figures_missing_alt.get(i) else {
                                emit("a11y-figure-missing");
                                return;
                            };
                            let mut key = StackKey::new();
                            let _ = write!(key, "a11y-figure-{}:{}", f.page, f.index);
                            emit(key.as_str());
                        },
                        move |s: &App, i: usize| {
                            let kk = chrome::kit(dark);
                            let Some(f) = report_build.figures_missing_alt.get(i) else {
                                return el();
                            };
                            let key = figure_key(f);
                            let alt_edit = s.edit.a11y.figure_alts.get(&key);
                            figure_row(s, kk, f, &key, alt_edit, i + 1 == fig_count)
                        },
                    )
                    .virtual_rows_version((current_key(s), st.report_ver, fig_count))
                    .virtual_overscan(1.0, 0.5)
                    .on_visible_rows(|s: &mut App, visible| {
                        update_visible_figures(s, visible);
                        false
                    });
                let figures = col().w_full().gap(8.0).child(heading).child(list);
                body = body.child(figures);
            }
            body
        }
    };
    col()
        .key("a11y-repair-body")
        .role("region")
        .label(t::a11y_pane_repair())
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .child(inner)
}

fn apply_width(k: &Kit, count: usize) -> f32 {
    let mut w: f32 = 0.0;
    for n in [1usize, count.max(1), 10, 99] {
        let label = t::a11y_apply(n as u64);
        let measured = rune::text::measure(&label, &[], k.ty.ui_medium, None).0.ceil();
        w = w.max(measured);
    }
    (w + 32.0).max(96.0)
}

fn footer(s: &App, k: &Kit, report: Option<&StandardsReport>) -> El {
    let st = &s.edit.a11y;
    if st.pane == Pane::Findings {
        return actions(k).child(close_button(k));
    }
    match report {
        None => actions(k).child(close_button(k)),
        Some(rep) if !has_anything_to_repair(rep) => actions(k).child(close_button(k)),
        Some(rep) => {
            let count = fix_count(st, rep);
            if count == 0 {
                actions(k)
                    .child(
                        text(t::a11y_apply_step())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(close_button(k))
            } else {
                let disabled = !rep.modify_permitted || lang_input_invalid(st, rep);
                let w = apply_width(k, count);
                actions(k)
                    .child(
                        Button::new(t::cancel())
                            .variant(ButtonVariant::Ghost)
                            .on_press(close)
                            .build(k)
                            .key("a11y-cancel"),
                    )
                    .child(
                        Button::new(t::a11y_apply(count as u64))
                            .variant(ButtonVariant::Submit)
                            .disabled(disabled)
                            .on_press(|s: &mut App, tx: &mut Tx| apply(s, tx))
                            .build(k)
                            .key("a11y-apply")
                            .w(w),
                    )
            }
        }
    }
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.a11y;
    if !st.open {
        return;
    }
    let report = cached_arc(s);
    let labels = [t::a11y_pane_findings(), t::a11y_pane_repair()];
    let picked = if st.pane == Pane::Repair { 1 } else { 0 };
    let pane_switch = SegmentedControl::new(&labels, Some(picked))
        .width(None)
        .label(t::a11y_pane_label())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            let pane = if i == 1 { Pane::Repair } else { Pane::Findings };
            if s.edit.a11y.pane != pane {
                let st = &mut s.edit.a11y;
                st.pane = pane;
                st.error = None;
                reset_crops_window(st);
            }
            ensure_cached(s);
        })
        .build(k)
        .key("a11y-pane");
    let head = pane_head(s, k, report.as_deref());
    let scroll_body = match st.pane {
        Pane::Findings => findings_body(s, k, report.as_ref()),
        Pane::Repair => repair_body(s, k, report.as_ref()),
    };
    let pane = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(0.0)
        .child(head)
        .child(scroll_body);
    let body = col()
        .w_full()
        .px(16.0)
        .gap(10.0)
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(row().w_full().child(pane_switch))
        .child(pane);
    let d = Dialog::new("accessibility", t::a11y_title())
        .close_button(false)
        .width(640.0)
        .height(582.0)
        .open(true)
        .on_close(close);
    d.child(body)
        .child(footer(s, k, report.as_deref()))
        .build(k, layer);
}

fn pill_row(
    s: &App,
    k: &Kit,
    key: &str,
    timer_key: &str,
    msg: &str,
    at: Instant,
    action: Option<(&str, El)>,
) -> El {
    let c = &k.c;
    let timer = chrome::Countdown::new(PILL_LIFE, at);
    let text_w = rune::text::measure(msg, &[], k.ty.small_medium, None).0.ceil();
    let action_w = action.as_ref().map_or(0.0, |(label, _)| {
        rune::text::measure(label, &[], k.ty.small_medium, None).0.ceil() + 18.0
    });
    let widest = text_w + action_w + 12.0 + 4.0 + 6.0 + 32.0;
    let avail = if s.canvas[0] > 0.0 {
        (s.canvas[0] - 32.0).max(0.0)
    } else {
        f32::INFINITY
    };
    let w = widest.min(avail.max(48.0));
    let mut p = row()
        .key(key.to_string())
        .role("status")
        .min_h(28.0)
        .w(w)
        .pl(12.0)
        .pr(4.0)
        .gap(6.0)
        .radius(14.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(
            text(msg.to_string())
                .font(k.ty.small_medium)
                .color(c.text_base)
                .wrap()
                .shrink()
                .min_w(0.0),
        );
    if let Some((_, btn)) = action {
        p = p.child(btn);
    }
    p = p.child(timer.line(timer_key, w, 14.0, k));
    row()
        .w_full()
        .px(16.0)
        .justify_center()
        .child(k.elevate(p, &k.elevation.floating))
}

/// The last repair's confirmation pill (with inline Undo) or the last jump's pill (Back to check).
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    if s.edit.a11y.open {
        return None;
    }
    let st = &s.edit.a11y;
    let now = Instant::now();
    let repaired_here = st.repaired_key.is_some() && st.repaired_key == current_key(s);
    if repaired_here
        && let Some((msg, at)) = &st.done_pill
        && now < *at + PILL_LIFE
    {
        let undo = Button::new(t::undo())
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut App, tx: &mut Tx| undo_repair(s, tx))
            .build(chrome::capsule_kit(k.dark))
            .hit_slop_xy(4.0, 2.0)
            .key("a11y-pill-undo");
        return Some(pill_row(
            s,
            k,
            "a11y-repair-pill",
            "a11y-pill-time",
            msg,
            *at,
            Some((t::undo(), undo)),
        ));
    }
    if let Some((msg, at)) = &st.jump_pill
        && now < *at + PILL_LIFE
    {
        let back = Button::new(t::a11y_back_to_check())
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.edit.a11y.jump_pill = None;
                open(s, Pane::Findings, tx);
            })
            .build(chrome::capsule_kit(k.dark))
            .hit_slop_xy(4.0, 2.0)
            .key("a11y-pill-back");
        return Some(pill_row(
            s,
            k,
            "a11y-jump-pill",
            "a11y-jump-time",
            msg,
            *at,
            Some((t::a11y_back_to_check(), back)),
        ));
    }
    None
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.a11y.error.clone()?;
    Some(chrome::error_pill(
        chrome::Failed {
            key: "a11y-error",
            title,
            about: None,
            fix: None,
            details: None,
            close: dismiss_error,
        },
        k,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color) -> f32 {
        0.2126 * c.r.clamp(0.0, 1.0)
            + 0.7152 * c.g.clamp(0.0, 1.0)
            + 0.0722 * c.b.clamp(0.0, 1.0)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn status_colors_meet_wcag_contrast_in_light_and_dark() {
        for dark in [false, true] {
            let k = rune_theme_opencode::kit(dark);
            let surfaces = [k.c.layer_01, k.c.layer_02];
            for (name, ink) in [
                ("pass text", pass_color(k)),
                ("fail text", fail_color(k)),
                ("warn text", warn_color(k)),
            ] {
                for bg in surfaces {
                    let ratio = contrast(ink, bg);
                    assert!(
                        ratio >= 4.5,
                        "{name} in {}: {ratio:.2}:1 on a panel",
                        if dark { "dark" } else { "light" }
                    );
                }
            }
            for (name, ink) in [
                ("pass glyph", pass_color(k)),
                ("fail glyph", fail_color(k)),
                ("warn glyph", warn_color(k)),
                ("neutral glyph", k.c.text_muted),
                ("review glyph", k.c.icon_muted),
            ] {
                for bg in surfaces {
                    let ratio = contrast(ink, bg);
                    assert!(
                        ratio >= 3.0,
                        "{name} in {}: {ratio:.2}:1 on a panel",
                        if dark { "dark" } else { "light" }
                    );
                }
            }
        }
    }

    fn failing_check(id: &str, auto_fixable: bool) -> StandardCheck {
        StandardCheck {
            id: id.to_string(),
            section: CheckSection::DocumentMetadata,
            title: id.to_string(),
            rule: String::new(),
            status: CheckStatus::Fail,
            value: String::new(),
            auto_fixable,
            guided_fixable: false,
            instances: Vec::new(),
        }
    }

    #[test]
    fn fix_counts_match_the_checks_that_flip_with_blank_and_filled_title() {
        let auto_ids = [
            "tagged",
            "structure-tree",
            "display-title",
            "page-tab-order",
            "content-tagged",
            "content-artifacts",
            "links-structure",
        ];
        let mut checks: Vec<StandardCheck> = auto_ids
            .iter()
            .map(|id| failing_check(id, true))
            .collect();
        checks.push(failing_check("xmp-metadata", true));
        checks.push(failing_check("document-title", false));
        checks.push(failing_check("document-language", false));
        checks.push(failing_check("fonts-embedded", false));
        let report = StandardsReport {
            checks,
            ..StandardsReport::default()
        };

        let mut st = State {
            auto_fix: true,
            ..State::default()
        };
        assert_eq!(auto_check_count(&report, true), auto_ids.len());
        assert_eq!(fix_count(&st, &report), auto_ids.len());
        assert!(!auto_changes(&report).contains(&t::a11y_chg_xmp().to_string()));

        st.title = TextEdit::new("Annual Report");
        assert_eq!(fix_count(&st, &report), auto_ids.len() + 2);
        st.auto_fix = false;
        assert_eq!(fix_count(&st, &report), 2);

        let titled = StandardsReport {
            doc_title: Some("Annual Report".into()),
            ..report
        };
        assert_eq!(auto_check_count(&titled, true), auto_ids.len() + 1);
        assert!(auto_changes(&titled).contains(&t::a11y_chg_xmp().to_string()));
    }

    /// A tagged PDF with `n` figures missing /Alt, ten to a page, each with a Layout /BBox over
    /// the grey square its marked content paints (a full 144×144 crop).
    fn figures_pdf(n: usize) -> Vec<u8> {
        const PER_PAGE: usize = 10;
        let pages = n.div_ceil(PER_PAGE).max(1);
        // 1 catalog, 2 page tree, then the pages, their contents, the tree root, <Document> and
        // the figures.
        let page_obj = |p: usize| 3 + p;
        let content_obj = |p: usize| 3 + pages + p;
        let root_obj = 3 + 2 * pages;
        let doc_obj = root_obj + 1;
        let fig_obj = |i: usize| doc_obj + 1 + i;
        let fig_box = |i: usize| {
            let y1 = 1660.0 - 165.0 * (i % PER_PAGE) as f32;
            [40.0, y1 - 150.0, 190.0, y1]
        };
        let refs = |objs: &mut dyn Iterator<Item = usize>| {
            objs.map(|o| format!("{o} 0 R")).collect::<Vec<_>>().join(" ")
        };
        let mut objs: Vec<Vec<u8>> = vec![
            format!(
                "<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot {root_obj} 0 R >>"
            )
            .into_bytes(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} /MediaBox [0 0 300 1700] >>",
                refs(&mut (0..pages).map(page_obj))
            )
            .into_bytes(),
        ];
        for p in 0..pages {
            objs.push(
                format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>", content_obj(p))
                    .into_bytes(),
            );
        }
        for p in 0..pages {
            let mut body = String::new();
            for i in (p * PER_PAGE)..((p + 1) * PER_PAGE).min(n) {
                let [x0, y0, x1, y1] = fig_box(i);
                body.push_str(&format!(
                    "/Figure << /MCID {} >> BDC 0.5 g {x0} {y0} {} {} re f EMC\n",
                    i % PER_PAGE,
                    x1 - x0,
                    y1 - y0
                ));
            }
            let mut s = format!("<< /Length {} >>\nstream\n", body.len()).into_bytes();
            s.extend_from_slice(body.as_bytes());
            s.extend_from_slice(b"\nendstream");
            objs.push(s);
        }
        objs.push(format!("<< /Type /StructTreeRoot /K [{doc_obj} 0 R] >>").into_bytes());
        objs.push(
            format!(
                "<< /Type /StructElem /S /Document /P {root_obj} 0 R /K [{}] >>",
                refs(&mut (0..n).map(fig_obj))
            )
            .into_bytes(),
        );
        for i in 0..n {
            let [x0, y0, x1, y1] = fig_box(i);
            objs.push(
                format!(
                    "<< /Type /StructElem /S /Figure /P {doc_obj} 0 R /Pg {} 0 R /K {} /A << /O /Layout /BBox [{x0} {y0} {x1} {y1}] >> >>",
                    page_obj(i / PER_PAGE),
                    i % PER_PAGE
                )
                .into_bytes(),
            );
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::with_capacity(objs.len());
        for (i, body) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes(),
        );
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// Scroll the Repair pane so figures \`window\` are near the view, the middle one on screen, as
    /// their tiles report it; render what that asks for, as the crop jobs would, in that order.
    /// The figures rendered, in order.
    fn scroll_to(
        crops: &mut Crops,
        plans: &HashMap<String, CropPlan>,
        doc: &Document,
        keys: &[String],
        window: std::ops::Range<usize>,
    ) -> Vec<String> {
        for k in keys {
            if !window.contains(&plans[k].order) && crops.near.contains(k) {
                crops.set_near(k, false);
            }
        }
        for k in &keys[window.clone()] {
            crops.set_near(k, true);
        }
        let mid = &keys[window.start + window.len() / 2];
        crops.set_shown(mid, true);
        let mut rendered = Vec::new();
        while let Some(k) = crops.next(plans) {
            let crop = render_crop(doc, &plans[&k], &CancelToken::new()).expect("crop renders");
            assert!(crop.width > 0 && crop.height > 0 && crop.width.max(crop.height) <= 144);
            assert_eq!(crop.rgba.len(), (crop.width * crop.height * 4) as usize);
            crops.insert(k.clone(), crop);
            rendered.push(k);
        }
        crops.set_shown(mid, false);
        rendered
    }

    fn checked_figures(n: usize) -> (Document, Vec<String>, HashMap<String, CropPlan>) {
        let doc = Document::from_bytes(figures_pdf(n), None).expect("open");
        let checked =
            run_check(&doc, Path::new("figures.pdf"), None, &CancelToken::new()).expect("check");
        let keys: Vec<String> = checked.report.figures_missing_alt.iter().map(figure_key).collect();
        assert_eq!(keys.len(), n);
        assert_eq!(checked.plans.len(), n, "every figure has a crop plan");
        (doc, keys, checked.plans)
    }

    /// Figure previews stopped at the 64th figure: a longer document showed placeholders for
    /// the rest however far the list was scrolled.
    #[test]
    fn figures_past_the_64th_get_previews_as_they_near_the_view() {
        let (doc, keys, plans) = checked_figures(90);
        let mut crops = Crops::default();
        for start in (0..90).step_by(6) {
            let window = start..(start + 8).min(90);
            let rendered = scroll_to(&mut crops, &plans, &doc, &keys, window.clone());
            // The tile on screen comes first, then the rest near it.
            if let Some(first) = rendered.first() {
                assert_eq!(first, &keys[window.start + window.len() / 2]);
            }
            for k in &keys[window] {
                assert!(crops.get(k).is_some(), "figure {k} has no preview near the view");
            }
        }
        for k in &keys[64..] {
            assert!(crops.held.contains_key(k), "figure {k} past the 64th never rendered");
        }
    }

    #[test]
    fn previews_away_from_the_view_stay_within_budget_and_come_back() {
        let (doc, keys, plans) = checked_figures(90);
        let mut crops = Crops::default();
        let mut most = 0;
        for start in (0..90).step_by(6) {
            scroll_to(&mut crops, &plans, &doc, &keys, start..(start + 8).min(90));
            assert!(crops.away_bytes() <= CROP_KEEP_BYTES);
            most = most.max(crops.held.values().map(|h| h.bytes).sum::<usize>());
        }
        let near_bytes = 8 * 144 * 144 * 4;
        assert!(most <= CROP_KEEP_BYTES + near_bytes, "held {most} bytes");
        // The top of the list left the view first, so it went first.
        assert!(crops.get(&keys[0]).is_none(), "the first figure's preview was kept");
        let rendered = scroll_to(&mut crops, &plans, &doc, &keys, 0..8);
        assert_eq!(rendered.len(), 8, "the top's previews render again: {rendered:?}");
        for k in &keys[0..8] {
            assert!(crops.get(k).is_some());
        }
        assert!(crops.away_bytes() <= CROP_KEEP_BYTES);
    }

    // ---- Virtualization and dialog-layout regression guards (#825) ----

    type Rt = rune::Runtime<App>;
    const TEST_FRAME: f64 = 1.0 / 60.0;

    fn settle_rt(rt: &mut Rt) {
        rt.invalidate();
        for _ in 0..4 {
            rt.frame(TEST_FRAME);
        }
    }

    fn synthetic_runtime(bytes: Vec<u8>, size: (f32, f32), text_scale: f32) -> Rt {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app(size)
            .headless_runtime(size, rune::Env::new(false, 1.0));
        if (text_scale - 1.0).abs() > 1e-4 {
            rt.set_system_text_scale(text_scale);
            settle_rt(&mut rt);
        }
        let doc = Document::from_bytes(bytes, None).expect("open test pdf");
        let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
        rt.update(move |s, _| {
            s.tabs.clear();
            s.active = 0;
            s.scale = 1.0;
            s.viewport = [size.0, size.1];
            s.canvas = [size.0, size.1];
            let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("figures.pdf"));
            tab.title = "figures.pdf".into();
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [size.0, size.1], 1.0);
            tab.view.viewport = [size.0, size.1];
            tab.view.placed = true;
            s.tabs = vec![tab];
        });
        rt.frame(TEST_FRAME);
        rt
    }

    fn synthetic_figure(i: usize) -> FigureMissingAlt {
        let page = i / 10 + 1;
        let index = i % 10;
        FigureMissingAlt {
            page,
            index,
            display_index: index + 1,
            bbox: None,
            elem_ref: None,
            label: "Figure".into(),
        }
    }

    fn figures_report(n: usize) -> StandardsReport {
        StandardsReport {
            checks: vec![StandardCheck {
                id: "figures-alt".into(),
                section: CheckSection::Structure,
                title: "Figures have alternative text".into(),
                rule: "7.3".into(),
                status: CheckStatus::Fail,
                value: String::new(),
                auto_fixable: false,
                guided_fixable: true,
                instances: Vec::new(),
            }],
            pass_count: 0,
            fail_count: 1,
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            figures_total: n,
            figures_missing_alt: (0..n).map(synthetic_figure).collect(),
            ..StandardsReport::default()
        }
    }

    fn dialog_report() -> StandardsReport {
        let mut report = figures_report(20);
        report.checks = vec![
            StandardCheck {
                id: "pdfua-claim".into(),
                section: CheckSection::Claims,
                title: "PDF/UA claim".into(),
                rule: String::new(),
                status: CheckStatus::Info,
                value: "1".into(),
                auto_fixable: false,
                guided_fixable: false,
                instances: Vec::new(),
            },
            StandardCheck {
                id: "document-title".into(),
                section: CheckSection::DocumentMetadata,
                title: "Document title".into(),
                rule: "7.1".into(),
                status: CheckStatus::Fail,
                value: String::new(),
                auto_fixable: false,
                guided_fixable: true,
                instances: Vec::new(),
            },
            StandardCheck {
                id: "figures-alt".into(),
                section: CheckSection::Structure,
                title: "Figures have alternative text".into(),
                rule: "7.3".into(),
                status: CheckStatus::Fail,
                value: String::new(),
                auto_fixable: false,
                guided_fixable: true,
                instances: Vec::new(),
            },
        ];
        report.fail_count = 2;
        report
    }

    fn empty_repair_report() -> StandardsReport {
        StandardsReport {
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            ..StandardsReport::default()
        }
    }

    fn install_repair_report(
        rt: &mut Rt,
        report: StandardsReport,
        extra_fix: Option<&str>,
    ) {
        let failed: HashSet<String> =
            report.figures_missing_alt.iter().map(figure_key).collect();
        let plans: HashMap<String, CropPlan> = report
            .figures_missing_alt
            .iter()
            .enumerate()
            .map(|(order, f)| {
                (
                    figure_key(f),
                    CropPlan { order, page: usize::MAX, rect: None },
                )
            })
            .collect();
        let extra_fix = extra_fix.map(str::to_string);
        rt.update(move |s, _| {
            let key = current_key(s).expect("active tab key");
            {
                let st = &mut s.edit.a11y;
                st.open = true;
                st.pane = Pane::Repair;
                st.error = None;
                st.auto_fix = false;
                st.report_ver = st.report_ver.wrapping_add(1);
                st.cached = Some((key.0, key.1, Arc::new(report)));
                st.plans = plans;
                st.plans_key = Some(key);
                reset_crops_window(st);
            }
            sync_draft(s);
            let st = &mut s.edit.a11y;
            st.crops.failed = failed;
            if let Some(k) = extra_fix {
                st.figure_decorative.insert(k);
            }
        });
        settle_rt(rt);
    }

    fn install_findings_report(rt: &mut Rt, report: StandardsReport) {
        rt.update(move |s, _| {
            let key = current_key(s).expect("active tab key");
            {
                let st = &mut s.edit.a11y;
                st.open = true;
                st.pane = Pane::Findings;
                st.error = None;
                st.report_ver = st.report_ver.wrapping_add(1);
                st.cached = Some((key.0, key.1, Arc::new(report)));
                st.plans = HashMap::new();
                st.plans_key = Some(key);
                reset_crops_window(st);
            }
            sync_draft(s);
        });
        settle_rt(rt);
    }

    fn assert_repair_virtual_bounds(rt: &Rt, label: &str) {
        let count = rt.elements().len();
        assert!(count < 800, "{label}: {count} elements mounted for 8657 figures");
        let st = &rt.state.edit.a11y;
        assert!(
            st.crops.shown.len() < 64,
            "{label}: {} shown figure crops",
            st.crops.shown.len()
        );
        assert!(
            st.crops.near.len() < 64,
            "{label}: {} near figure crops",
            st.crops.near.len()
        );
    }

    fn assert_findings_virtual_bounds(rt: &Rt, label: &str) {
        let count = rt.elements().len();
        assert!(count < 600, "{label}: {count} elements mounted for findings list");
    }

    #[test]
    fn repair_pane_virtualizes_8657_figures_across_scroll_positions() {
        let n = 8657;
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_repair_report(&mut rt, figures_report(n), None);

        let max_y = rt
            .scroll_max_f64("a11y-repair-body")
            .expect("repair body scroll")
            .1;
        assert!(max_y > 900_000.0, "repair scroll max {max_y} spans all rows");
        assert!(rt.find("a11y-figure-1:0").is_some(), "top figure mounted");
        assert!(rt.find("a11y-figure-866:6").is_none(), "bottom row unmounted at top");
        assert_repair_virtual_bounds(&rt, "top");

        let (x, y) = rt.find("a11y-repair-body").expect("repair body center");
        let before = rt
            .scroll_offset_f64("a11y-repair-body")
            .expect("repair offset")
            .1;
        rt.wheel_event(rune::WheelEvent::new(0.0, -500.0).precise(true).at(x, y));
        for _ in 0..4 {
            rt.frame(TEST_FRAME);
        }
        let after = rt
            .scroll_offset_f64("a11y-repair-body")
            .expect("repair offset")
            .1;
        assert!(after > before, "wheel scrolled repair list from {before} to {after}");
        assert_repair_virtual_bounds(&rt, "wheel");

        let max_y = rt
            .scroll_max_f64("a11y-repair-body")
            .expect("repair body scroll")
            .1;
        rt.update(|_, tx| {
            tx.scroll_to_instant("a11y-repair-body", 0.0, (max_y * 0.5) as f32);
        });
        settle_rt(&mut rt);
        assert_repair_virtual_bounds(&rt, "middle");
        let mounted_mid = rt.elements().iter().any(|e| {
            e.key.as_deref().is_some_and(|k| {
                k.strip_prefix("a11y-figure-")
                    .and_then(|rest| rest.split(':').next())
                    .and_then(|page| page.parse::<usize>().ok())
                    .is_some_and(|page| (100..8500).contains(&page))
            })
        });
        assert!(mounted_mid, "a middle-row figure is mounted at the middle offset");

        rt.update(|_, tx| tx.scroll_to_bottom_instant("a11y-repair-body"));
        settle_rt(&mut rt);
        assert_repair_virtual_bounds(&rt, "bottom");
        assert!(
            rt.find("a11y-figure-866:6").is_some(),
            "last figure row mounts at the bottom"
        );

        // Closing and reopening mid-exit must remount the virtual list fresh and repopulate
        // the visible/near figure windows instead of keeping a stale empty range.
        rt.update(|s, _| close(s));
        rt.frame(TEST_FRAME);
        rt.update(|s, tx| open(s, Pane::Repair, tx));
        settle_rt(&mut rt);
        assert!(
            !rt.state.edit.a11y.crops.shown.is_empty(),
            "shown crops stay populated after close/reopen"
        );
        assert!(
            !rt.state.edit.a11y.crops.near.is_empty(),
            "near crops stay populated after close/reopen"
        );
    }

    #[test]
    fn repair_pane_preserves_and_applies_edits_across_virtual_scroll() {
        let n = 8657;
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_repair_report(&mut rt, figures_report(n), None);

        rt.try_click("a11y-alt-1:0").expect("click first figure alt input");
        rt.key(rune::KeyEvent { key: rune::Key::Text("top alt".into()), mods: rune::Mods::default() });
        settle_rt(&mut rt);
        assert_eq!(
            rt.state.edit.a11y.figure_alts.get("1:0").map(|e| e.text.as_str()),
            Some("top alt"),
            "top figure edit is kept in state"
        );
        assert_eq!(
            fix_count(
                &rt.state.edit.a11y,
                cached_report(&rt.state).expect("cached report")
            ),
            1
        );

        rt.update(|_, tx| tx.scroll_key_to("a11y-figure-401:0", 0.0));
        settle_rt(&mut rt);
        assert!(rt.find("a11y-alt-401:0").is_some(), "item 4000 is mounted");
        assert!(rt.find("a11y-figure-1:0").is_none(), "item 0 is unmounted after scroll");

        rt.try_click("a11y-decorative-401:0").expect("toggle decorative on 401:0");
        settle_rt(&mut rt);
        assert!(rt.state.edit.a11y.figure_decorative.contains("401:0"));
        assert_eq!(
            fix_count(
                &rt.state.edit.a11y,
                cached_report(&rt.state).expect("cached report")
            ),
            2
        );

        rt.try_click("a11y-alt-401:1").expect("click mid-list alt input");
        rt.key(rune::KeyEvent { key: rune::Key::Text("mid alt".into()), mods: rune::Mods::default() });
        settle_rt(&mut rt);
        assert_eq!(
            rt.state.edit.a11y.figure_alts.get("401:1").map(|e| e.text.as_str()),
            Some("mid alt")
        );
        assert_eq!(
            fix_count(
                &rt.state.edit.a11y,
                cached_report(&rt.state).expect("cached report")
            ),
            3
        );

        rt.update(|_, tx| tx.scroll_to_instant("a11y-repair-body", 0.0, 0.0));
        settle_rt(&mut rt);
        assert!(rt.find("a11y-alt-1:0").is_some(), "item 0 remounts at top");
        assert_eq!(
            rt.state.edit.a11y.figure_alts.get("1:0").map(|e| e.text.as_str()),
            Some("top alt"),
            "top edit survives scrolling away and back"
        );
        assert!(rt.state.edit.a11y.figure_decorative.contains("401:0"));
        assert_eq!(
            rt.state.edit.a11y.figure_alts.get("401:1").map(|e| e.text.as_str()),
            Some("mid alt"),
            "mid-list edit survives scrolling away and back"
        );
        assert_eq!(
            fix_count(
                &rt.state.edit.a11y,
                cached_report(&rt.state).expect("cached report")
            ),
            3
        );

        // Real multi-figure PDF: edits made at the top and far down the virtual list apply
        // through the real EditDoc operation.
        let tmp = write_temp_pdf("a11y-repair-apply", figures_pdf(30));
        crate::init_headless_process();
        let mut rt2 = crate::build_headless_app((1180.0, 860.0))
            .headless_runtime((1180.0, 860.0), rune::Env::new(false, 1.0));
        let path = tmp.1.clone();
        rt2.update(move |s, _| {
            s.tabs.clear();
            s.open_path(path);
        });
        settle_rt(&mut rt2);
        crate::edit::editor_at(&mut rt2.state, 0).expect("editor opens");
        let key = current_key(&rt2.state).expect("current key");
        let doc = rt2.state.tab().and_then(|t| t.doc.clone()).expect("open doc");
        let checked =
            run_check(&doc, &tmp.1, None, &CancelToken::new()).expect("standards check");
        assert_eq!(checked.report.figures_missing_alt.len(), 30);
        let failed: HashSet<String> =
            checked.report.figures_missing_alt.iter().map(figure_key).collect();
        let report = Arc::new(checked.report);
        let plans = checked.plans;
        rt2.update(move |s, _| {
            {
                let st = &mut s.edit.a11y;
                st.open = true;
                st.pane = Pane::Repair;
                st.error = None;
                st.auto_fix = false;
                st.report_ver = st.report_ver.wrapping_add(1);
                st.cached = Some((key.0, key.1, report));
                st.plans = plans;
                st.plans_key = Some(key);
                reset_crops_window(st);
            }
            sync_draft(s);
            let st = &mut s.edit.a11y;
            st.auto_fix = false;
            st.crops.failed = failed;
        });
        settle_rt(&mut rt2);

        rt2.try_click("a11y-alt-1:0").expect("click top figure on real pdf");
        rt2.key(rune::KeyEvent { key: rune::Key::Text("Top real alt".into()), mods: rune::Mods::default() });
        settle_rt(&mut rt2);
        rt2.update(|_, tx| tx.scroll_key_to("a11y-figure-3:0", 0.0));
        settle_rt(&mut rt2);
        assert!(rt2.find("a11y-alt-3:0").is_some(), "far figure mounted on real pdf");
        rt2.try_click("a11y-alt-3:0").expect("click far figure alt");
        rt2.key(rune::KeyEvent { key: rune::Key::Text("Far real alt".into()), mods: rune::Mods::default() });
        settle_rt(&mut rt2);
        rt2.try_click("a11y-decorative-3:1").expect("toggle far decorative");
        settle_rt(&mut rt2);
        assert!(
            rt2.state.edit.a11y.figure_decorative.contains("3:1"),
            "decorative 3:1 not toggled; decorative={:?} alts={:?}",
            rt2.state.edit.a11y.figure_decorative,
            rt2.state.edit.a11y.figure_alts.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            fix_count(
                &rt2.state.edit.a11y,
                cached_report(&rt2.state).expect("cached report")
            ),
            3
        );
        rt2.update(apply);
        assert!(rt2.state.edit.a11y.error.is_none(), "apply failed: {:?}", rt2.state.edit.a11y.error);
        let new_doc = rt2.state.tab().and_then(|t| t.doc.clone()).expect("edited doc");
        let after = run_check(&new_doc, &tmp.1, None, &CancelToken::new())
            .expect("post-apply check");
        assert!(after.report.modify_permitted);
        assert_eq!(
            after.report.figures_total, 29,
            "the decorative figure left the structure tree"
        );
        assert_eq!(
            after.report.figures_missing_alt.len(),
            27,
            "two alt figures and one decorative figure apply across the virtual list"
        );
        let per_page = |page: usize| {
            after
                .report
                .figures_missing_alt
                .iter()
                .filter(|f| f.page == page)
                .count()
        };
        assert_eq!((per_page(1), per_page(2), per_page(3)), (9, 10, 8));
    }

    #[test]
    fn findings_pane_virtualizes_8657_instances_and_8000_checks() {
        let instances_report = {
            let instances = (0..8657)
                .map(|i| reader_ops::inspect::CheckInstance {
                    page: i / 10 + 1,
                    label: "Instance".into(),
                    detail: None,
                    bbox: None,
                    elem_ref: None,
                })
                .collect();
            StandardsReport {
                checks: vec![StandardCheck {
                    id: "figures-alt".into(),
                    section: CheckSection::Structure,
                    title: "Figures have alternative text".into(),
                    rule: "7.3".into(),
                    status: CheckStatus::Fail,
                    value: String::new(),
                    auto_fixable: false,
                    guided_fixable: true,
                    instances,
                }],
                fail_count: 1,
                tagged_marked: true,
                has_struct_tree: true,
                display_doc_title: true,
                modify_permitted: true,
                ..StandardsReport::default()
            }
        };
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_findings_report(&mut rt, instances_report);
        assert_findings_virtual_bounds(&rt, "instances top");

        rt.try_click("a11y-check-figures-alt").expect("expand check");
        settle_rt(&mut rt);
        assert!(rt.state.edit.a11y.expanded.contains("figures-alt"));
        assert!(rt.find("a11y-instance-figures-alt-0").is_some());
        assert!(rt.find("a11y-show-all-figures-alt").is_some());
        assert_findings_virtual_bounds(&rt, "instances preview");

        rt.try_click("a11y-show-all-figures-alt").expect("show all instances");
        settle_rt(&mut rt);
        assert!(rt.state.edit.a11y.show_all.contains("figures-alt"));
        assert_findings_virtual_bounds(&rt, "instances all top");
        assert!(rt.find("a11y-instance-figures-alt-0").is_some());
        let max_y = rt
            .scroll_max_f64("a11y-findings-body")
            .expect("findings scroll")
            .1;
        assert!(max_y > 200_000.0, "findings scroll max {max_y} spans 8657 instances");

        rt.update(|_, tx| {
            tx.scroll_to_instant("a11y-findings-body", 0.0, (max_y * 0.5) as f32);
        });
        settle_rt(&mut rt);
        assert_findings_virtual_bounds(&rt, "instances middle");
        let rows_mounted = rt
            .elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("a11y-instance-figures-alt-"))
            })
            .count();
        assert!(rows_mounted > 0 && rows_mounted < 64, "mounted {rows_mounted} instance rows mid-list");

        rt.update(|_, tx| tx.scroll_to_bottom_instant("a11y-findings-body"));
        settle_rt(&mut rt);
        assert_findings_virtual_bounds(&rt, "instances bottom");
        assert!(
            rt.find("a11y-instance-figures-alt-8656").is_some(),
            "last instance row mounts at bottom"
        );

        rt.update(|_, tx| tx.scroll_to_instant("a11y-findings-body", 0.0, 0.0));
        settle_rt(&mut rt);
        rt.try_click("a11y-check-figures-alt").expect("collapse check");
        settle_rt(&mut rt);
        assert!(!rt.state.edit.a11y.expanded.contains("figures-alt"));
        assert!(
            !rt.state.edit.a11y.show_all.contains("figures-alt"),
            "collapsing clears Show all"
        );
        assert!(rt.find("a11y-instance-figures-alt-0").is_none());

        // 8,000 checks across two sections.
        let checks_report = {
            let checks = (0..8000)
                .map(|i| StandardCheck {
                    id: format!("check-{i}"),
                    section: if i % 2 == 0 {
                        CheckSection::DocumentMetadata
                    } else {
                        CheckSection::Structure
                    },
                    title: format!("Check {i}"),
                    rule: format!("Rule {i}"),
                    status: CheckStatus::Pass,
                    value: String::new(),
                    auto_fixable: false,
                    guided_fixable: false,
                    instances: Vec::new(),
                })
                .collect();
            StandardsReport {
                checks,
                pass_count: 8000,
                tagged_marked: true,
                has_struct_tree: true,
                display_doc_title: true,
                modify_permitted: true,
                ..StandardsReport::default()
            }
        };
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_findings_report(&mut rt, checks_report);
        assert_findings_virtual_bounds(&rt, "checks top");
        assert!(rt.find("a11y-check-check-0").is_some());
        let max_y = rt
            .scroll_max_f64("a11y-findings-body")
            .expect("findings scroll")
            .1;
        assert!(max_y > 300_000.0, "findings scroll max {max_y} spans 8000 checks");
        rt.update(|_, tx| {
            tx.scroll_to_instant("a11y-findings-body", 0.0, (max_y * 0.5) as f32);
        });
        settle_rt(&mut rt);
        assert_findings_virtual_bounds(&rt, "checks middle");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("a11y-findings-body"));
        settle_rt(&mut rt);
        assert_findings_virtual_bounds(&rt, "checks bottom");
        assert!(
            rt.find("a11y-check-check-7999").is_some(),
            "last check row mounts at bottom"
        );
    }

    fn rect_inside(outer: [f32; 4], inner: [f32; 4], tol: f32) -> bool {
        inner[0] >= outer[0] - tol
            && inner[1] >= outer[1] - tol
            && inner[0] + inner[2] <= outer[0] + outer[2] + tol
            && inner[1] + inner[3] <= outer[1] + outer[3] + tol
    }

    #[test]
    fn accessibility_dialog_fits_without_clipping_or_overflow_across_viewports() {
        let cases = [
            ((1180.0, 860.0), 1.0),
            ((668.0, 436.0), 1.0),
            ((680.0, 480.0), 1.0),
            ((580.0, 480.0), 1.5),
        ];
        for ((w, h), scale) in cases {
            for pane in [Pane::Findings, Pane::Repair] {
                let mut rt = synthetic_runtime(figures_pdf(1), (w, h), scale);
                match pane {
                    Pane::Findings => install_findings_report(&mut rt, dialog_report()),
                    Pane::Repair => install_repair_report(&mut rt, dialog_report(), Some("1:0")),
                }
                let elems = rt.elements();
                let dlg = elems
                    .iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some("accessibility-dialog"))
                    .unwrap_or_else(|| panic!("{w}x{h}@{scale} {pane:?}: dialog not found"));
                let (lw, lh) = rt.viewport();
                let panel = dlg.rect;
                let tag = format!("{w}x{h}@{scale} (logical {lw:.1}x{lh:.1}) {pane:?} panel={panel:?}");
                assert!(
                    panel[0] >= -0.5 && panel[1] >= -0.5,
                    "{tag}: panel starts outside window"
                );
                assert!(
                    panel[0] + panel[2] <= lw + 0.5 && panel[1] + panel[3] <= lh + 0.5,
                    "{tag}: panel overflows logical window {lw}x{lh}"
                );
                let prefix = format!("{}/", dlg.path);
                let child = |key: &str| {
                    elems.iter().find(|e| {
                        !e.exiting && e.path.starts_with(&prefix) && e.key.as_deref() == Some(key)
                    })
                };
                let header = child("header").unwrap_or_else(|| panic!("{tag}: header missing"));
                assert!(rect_inside(panel, header.rect, 1.0), "{tag}: header {:?} outside panel", header.rect);
                let title_text = t::a11y_title();
                let header_prefix = format!("{}/", header.path);
                let title = elems
                    .iter()
                    .find(|e| {
                        !e.exiting
                            && e.path.starts_with(&header_prefix)
                            && e.role == "text"
                            && e.text.as_deref() == Some(title_text)
                    })
                    .unwrap_or_else(|| panic!("{tag}: dialog title text missing"));
                assert!(
                    rect_inside(panel, title.rect, 1.0),
                    "{tag}: title {:?} outside panel",
                    title.rect
                );
                assert!(
                    rect_inside(header.rect, title.rect, 2.0),
                    "{tag}: title {:?} unclipped in header {:?}",
                    title.rect,
                    header.rect
                );
                let body_key = match pane {
                    Pane::Findings => "a11y-findings-body",
                    Pane::Repair => "a11y-repair-body",
                };
                for key in ["a11y-pane", "a11y-head", body_key] {
                    let e = child(key).unwrap_or_else(|| panic!("{tag}: {key} missing"));
                    assert!(
                        rect_inside(panel, e.rect, 1.0),
                        "{tag}: {key} {:?} outside panel",
                        e.rect
                    );
                }
                let footer_key = match pane {
                    Pane::Findings => "a11y-close",
                    Pane::Repair => "a11y-apply",
                };
                let footer_btn = child(footer_key)
                    .unwrap_or_else(|| panic!("{tag}: {footer_key} missing"));
                assert!(
                    rect_inside(panel, footer_btn.rect, 1.0),
                    "{tag}: {footer_key} {:?} outside panel",
                    footer_btn.rect
                );
                if pane == Pane::Repair {
                    let cancel = child("a11y-cancel").unwrap_or_else(|| panic!("{tag}: a11y-cancel missing"));
                    assert!(
                        rect_inside(panel, cancel.rect, 1.0),
                        "{tag}: a11y-cancel {:?} outside panel",
                        cancel.rect
                    );
                } else {
                    for key in ["a11y-claims-note", "a11y-check-pdfua-claim", "a11y-check-title-pdfua-claim"] {
                        assert!(child(key).is_some(), "{tag}: {key} missing");
                    }
                }
            }

            // Empty Repair state: the call to action must stay reachable on short/zoomed
            // viewports, either already in view or after scrolling the Repair body.
            let mut rt = synthetic_runtime(figures_pdf(1), (w, h), scale);
            install_repair_report(&mut rt, empty_repair_report(), None);
            let (lw, lh) = rt.viewport();
            let tag = format!("{w}x{h}@{scale} (logical {lw:.1}x{lh:.1}) Repair(empty)");
            let measure = |rt: &Rt| {
                let elems = rt.elements();
                let dlg = elems
                    .iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some("accessibility-dialog"))
                    .unwrap_or_else(|| panic!("{tag}: dialog not found"));
                let panel = dlg.rect;
                let prefix = format!("{}/", dlg.path);
                let child = |key: &str| {
                    elems.iter().find(|e| {
                        !e.exiting && e.path.starts_with(&prefix) && e.key.as_deref() == Some(key)
                    })
                };
                let body = child("a11y-repair-body")
                    .unwrap_or_else(|| panic!("{tag}: body missing"));
                let show = child("a11y-show-findings")
                    .unwrap_or_else(|| panic!("{tag}: a11y-show-findings missing"));
                (panel, body.rect, show.rect)
            };
            let (panel, body, show) = measure(&rt);
            assert!(
                panel[0] >= -0.5 && panel[1] >= -0.5,
                "{tag}: panel starts outside window"
            );
            assert!(
                panel[0] + panel[2] <= lw + 0.5 && panel[1] + panel[3] <= lh + 0.5,
                "{tag}: panel overflows logical window {lw}x{lh}"
            );
            assert!(
                rect_inside(panel, body, 1.0),
                "{tag}: repair body {body:?} outside panel {panel:?}"
            );
            let fits = |panel: [f32; 4], body: [f32; 4], show: [f32; 4]| {
                rect_inside(body, show, 1.0) && rect_inside(panel, show, 1.0)
            };
            if !fits(panel, body, show) {
                let max_y = rt
                    .scroll_max_f64("a11y-repair-body")
                    .expect("empty repair body scroll")
                    .1;
                assert!(
                    max_y > 0.0,
                    "{tag}: show findings {show:?} clipped in body {body:?} with no scroll"
                );
                rt.update(|_, tx| tx.scroll_to_bottom_instant("a11y-repair-body"));
                settle_rt(&mut rt);
                let (panel, body, show) = measure(&rt);
                assert!(
                    fits(panel, body, show),
                    "{tag}: show findings {show:?} not inside body {body:?} / panel {panel:?} after scrolling to bottom"
                );
            }
        }
    }

    fn status_check(id: &str, status: CheckStatus, section: CheckSection) -> StandardCheck {
        StandardCheck {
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

    fn status_report() -> StandardsReport {
        let mut figures = status_check("figures-alt", CheckStatus::Fail, CheckSection::Structure);
        figures.instances = vec![
            reader_ops::inspect::CheckInstance {
                page: 1,
                label: "Figure 1".into(),
                detail: None,
                bbox: None,
                elem_ref: None,
            },
            reader_ops::inspect::CheckInstance {
                page: 1,
                label: "Figure 2".into(),
                detail: None,
                bbox: None,
                elem_ref: None,
            },
        ];
        let mut checks = vec![
            status_check("pdfua-claim", CheckStatus::Info, CheckSection::Claims),
            status_check("check-pass", CheckStatus::Pass, CheckSection::DocumentMetadata),
            status_check("check-fail", CheckStatus::Fail, CheckSection::DocumentMetadata),
            status_check("check-warn", CheckStatus::Warn, CheckSection::DocumentMetadata),
            status_check("check-na", CheckStatus::NotApplicable, CheckSection::FontsText),
            status_check("check-review", CheckStatus::Review, CheckSection::NeedsPerson),
            figures,
        ];
        checks[0].value = "1".into();
        StandardsReport {
            checks,
            pass_count: 1,
            fail_count: 2,
            warn_count: 1,
            review_count: 1,
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            figures_total: 2,
            figures_missing_alt: vec![synthetic_figure(0), synthetic_figure(1)],
            ..StandardsReport::default()
        }
    }

    fn dialog_a11y_issues(rt: &Rt, label: &str) -> Vec<String> {
        let issues = rt.a11y_audit();
        let mut dialog = Vec::new();
        let mut other = Vec::new();
        for issue in &issues {
            let in_dialog = issue
                .key
                .as_deref()
                .is_some_and(|k| k.starts_with("a11y") || k == "accessibility-dialog");
            if in_dialog {
                dialog.push(format!(
                    "{:?} on {:?} ({}): {}",
                    issue.rule, issue.key, issue.role, issue.detail
                ));
            } else {
                other.push(format!(
                    "{:?} on {:?} ({}): {}",
                    issue.rule, issue.key, issue.role, issue.detail
                ));
            }
        }
        if !other.is_empty() {
            println!("{label}: a11y issues outside the Accessibility dialog: {other:#?}");
        }
        dialog
    }

    #[test]
    fn accessibility_dialog_passes_a11y_audit_on_findings_and_repair() {
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_findings_report(&mut rt, status_report());
        rt.update(|s, _| {
            s.edit.a11y.expanded.insert("figures-alt".into());
            s.edit.a11y.findings_ver = s.edit.a11y.findings_ver.wrapping_add(1);
            rebuild_findings_rows(s);
        });
        settle_rt(&mut rt);
        let issues = dialog_a11y_issues(&rt, "findings");
        assert!(issues.is_empty(), "findings issues: {issues:#?}");

        let mut rt = synthetic_runtime(figures_pdf(2), (1180.0, 860.0), 1.0);
        install_repair_report(&mut rt, figures_report(2), None);
        rt.update(|s, _| {
            s.edit.a11y.figure_alts.insert("1:0".into(), TextEdit::new("image"));
        });
        settle_rt(&mut rt);
        let issues = dialog_a11y_issues(&rt, "repair");
        assert!(issues.is_empty(), "repair issues: {issues:#?}");
    }

    #[test]
    fn check_rows_expose_status_and_expand_from_the_keyboard() {
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        install_findings_report(&mut rt, status_report());

        let find = |rt: &Rt, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing element {key}"))
        };
        let expandable = find(&rt, "a11y-check-figures-alt");
        assert!(expandable.focusable, "expandable check row is focusable");
        assert_eq!(expandable.role, "button");
        assert_eq!(expandable.expanded, Some(false));
        let name = expandable
            .accessible_name
            .as_deref()
            .or(expandable.label.as_deref())
            .unwrap_or("");
        assert!(
            name.contains(t::a11y_status_fail()),
            "expandable row name {name:?} carries its status"
        );
        assert!(
            expandable.description.as_deref().is_some_and(|d| d.contains("7.1")),
            "expandable row description carries its rule"
        );

        for (id, status) in [
            ("check-pass", t::a11y_status_pass()),
            ("check-fail", t::a11y_status_fail()),
            ("check-warn", t::a11y_status_warn()),
            ("check-review", t::a11y_needs_person()),
        ] {
            let e = find(&rt, &format!("a11y-check-{id}"));
            let name = e
                .accessible_name
                .as_deref()
                .or(e.label.as_deref())
                .unwrap_or("");
            assert!(
                name.contains(status),
                "check {id} name {name:?} does not carry status {status:?}"
            );
        }

        rt.update(|_, tx| tx.focus("a11y-check-figures-alt", true));
        settle_rt(&mut rt);
        assert!(find(&rt, "a11y-check-figures-alt").focused, "row takes focus");
        rt.key(rune::KeyEvent {
            key: rune::Key::Text(" ".into()),
            mods: rune::Mods::default(),
        });
        settle_rt(&mut rt);
        assert!(rt.state.edit.a11y.expanded.contains("figures-alt"), "Space expands");
        assert_eq!(find(&rt, "a11y-check-figures-alt").expanded, Some(true));
        rt.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: rune::Mods::default(),
        });
        settle_rt(&mut rt);
        assert!(!rt.state.edit.a11y.expanded.contains("figures-alt"), "Return collapses");
    }

    #[test]
    fn warning_only_section_summary_names_warnings() {
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        let report = StandardsReport {
            checks: vec![
                status_check("warn-a", CheckStatus::Warn, CheckSection::DocumentMetadata),
                status_check("warn-b", CheckStatus::Warn, CheckSection::DocumentMetadata),
            ],
            warn_count: 2,
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            ..StandardsReport::default()
        };
        install_findings_report(&mut rt, report);
        let elems = rt.elements();
        let warns = t::a11y_sec_warns(2);
        let all_pass = t::a11y_sec_all_pass(2);
        assert!(
            elems
                .iter()
                .any(|e| e.role == "text" && e.text.as_deref() == Some(warns.as_str())),
            "warning-only section shows {warns:?}"
        );
        assert!(
            !elems
                .iter()
                .any(|e| e.role == "text" && e.text.as_deref() == Some(all_pass.as_str())),
            "warning-only section does not say all pass"
        );
        let heading = section_title(CheckSection::DocumentMetadata);
        assert!(
            elems.iter().any(|e| {
                e.role == "heading" && e.level == Some(2) && e.text.as_deref() == Some(heading)
            }),
            "section title is a level 2 heading"
        );
    }

    fn inject_check_result(rt: &mut Rt, result: Result<Checked, String>) {
        rt.update(move |s, _| {
            let key = current_key(s).expect("active tab key");
            let (send, rx) = channel();
            let job = {
                let st = &mut s.edit.a11y;
                st.open = true;
                st.pane = Pane::Findings;
                st.job = st.job.wrapping_add(1);
                st.rx = Some(rx);
                st.job_key = Some(key);
                st.check_failed = false;
                st.check_error = None;
                st.job
            };
            send.send(CheckMsg { job, key, result }).expect("send check result");
        });
        settle_rt(rt);
    }

    #[test]
    fn check_completion_and_failure_announcements() {
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        let _ = rt.take_announcements();
        let mut report = dialog_report();
        report.warn_count = 1;
        let expected = check_summary(&report);
        inject_check_result(
            &mut rt,
            Ok(Checked { report: report.clone(), plans: HashMap::new() }),
        );
        let anns = rt.take_announcements();
        assert_eq!(anns, vec![(expected, rune::LiveRegion::Polite)]);

        inject_check_result(&mut rt, Err("boom".into()));
        let anns = rt.take_announcements();
        assert_eq!(
            anns,
            vec![(t::a11y_check_failed_title().to_string(), rune::LiveRegion::Assertive)]
        );
        assert_eq!(rt.state.edit.a11y.check_error.as_deref(), Some("boom"));
        assert!(rt.state.edit.a11y.check_failed);
    }

    #[test]
    fn repair_completion_announces_flipped_count_and_figure_fix() {
        let mut rt = synthetic_runtime(figures_pdf(1), (1180.0, 860.0), 1.0);
        let _ = rt.take_announcements();
        let after = StandardsReport {
            checks: vec![
                status_check("document-title", CheckStatus::Pass, CheckSection::DocumentMetadata),
                status_check("figures-alt", CheckStatus::Fail, CheckSection::Structure),
            ],
            pass_count: 1,
            fail_count: 1,
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            ..StandardsReport::default()
        };
        rt.update(|s, _| {
            let key = current_key(s).expect("active tab key");
            s.edit.a11y.pending_repair = Some(PendingRepair {
                key,
                before_fails: 2,
                before_fail_ids: ["document-title".to_string(), "figures-alt".to_string()]
                    .into_iter()
                    .collect(),
                figure_fixes: 0,
                figure_details: Vec::new(),
            });
        });
        inject_check_result(
            &mut rt,
            Ok(Checked { report: after.clone(), plans: HashMap::new() }),
        );
        let anns = rt.take_announcements();
        assert_eq!(
            anns,
            vec![(t::a11y_head_repaired(1, 2, 1), rune::LiveRegion::Polite)]
        );

        let after_figure = StandardsReport {
            checks: vec![status_check("figures-alt", CheckStatus::Fail, CheckSection::Structure)],
            fail_count: 1,
            tagged_marked: true,
            has_struct_tree: true,
            display_doc_title: true,
            modify_permitted: true,
            ..StandardsReport::default()
        };
        rt.update(|s, _| {
            let key = current_key(s).expect("active tab key");
            s.edit.a11y.pending_repair = Some(PendingRepair {
                key,
                before_fails: 0,
                before_fail_ids: HashSet::new(),
                figure_fixes: 1,
                figure_details: vec![(2, 3, false)],
            });
        });
        inject_check_result(
            &mut rt,
            Ok(Checked { report: after_figure, plans: HashMap::new() }),
        );
        let anns = rt.take_announcements();
        assert_eq!(
            anns,
            vec![(t::a11y_figure_alt_saved(2, 3), rune::LiveRegion::Polite)]
        );
    }

    #[test]
    fn undo_repair_announces_politely() {
        let tmp = write_temp_pdf("a11y-announce-undo", figures_pdf(2));
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1180.0, 860.0))
            .headless_runtime((1180.0, 860.0), rune::Env::new(false, 1.0));
        let path = tmp.1.clone();
        rt.update(move |s, _| {
            s.tabs.clear();
            s.open_path(path);
        });
        settle_rt(&mut rt);
        crate::edit::editor_at(&mut rt.state, 0).expect("editor opens");
        assert!(
            crate::edit::apply(
                &mut rt.state,
                Op::RepairAccessibility {
                    spec: AccessibilityRepairSpec {
                        auto_fix: false,
                        title: Some("Report".into()),
                        lang: None,
                        figures: Vec::new(),
                    },
                },
            )
            .is_some(),
            "repair applies"
        );
        let _ = rt.take_announcements();
        rt.update(undo_repair);
        settle_rt(&mut rt);
        let anns = rt.take_announcements();
        assert!(
            anns.iter().any(|(text, how)| {
                text == t::a11y_head_undone() && *how == rune::LiveRegion::Polite
            }),
            "undo announcement missing: {anns:?}"
        );
    }

    fn write_temp_pdf(name: &str, bytes: Vec<u8>) -> TempPdf {
        let dir = std::env::temp_dir().join(format!("reader-a11y-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.pdf");
        std::fs::write(&path, bytes).unwrap();
        TempPdf(dir, path)
    }

    struct TempPdf(std::path::PathBuf, std::path::PathBuf);
    impl Drop for TempPdf {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
