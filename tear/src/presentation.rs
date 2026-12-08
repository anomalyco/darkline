//! The presentation session over a real /Trans and /Dur deck, named-action dispatch over real
//! link annotations, and /GoToR path and target resolution over a real fixture tree. No bridge,
//! no adapter: every step is a call into `reader-core` or `reader-ops` in this process.

use crate::common;
use reader_core::action::NamedAction;
use reader_core::gotor::{self, FileSpec, Outside, RemoteDest, Resolution};
use reader_core::outline::LinkTarget;
use reader_core::presentation::{Presentation, PresentationConfig, PresentationEffect, PresentationEvent, PresentationPhase};
use reader_core::transition::{LayerPlan, PagePresentation, PageTransition, TransitionDirection, TransitionMotion, TransitionPlan, TransitionStyle};
use reader_core::Document;
use reader_ops::edit::{self, Op, Pick, SaveOptions};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tear_host::{expect_eq, g, Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

// ---------------------------------------------------------------------------------------------
// Shared PDF tags and bytes
// ---------------------------------------------------------------------------------------------

fn num(v: f32) -> String {
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

fn pdf_string(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii() && !c.is_ascii_control() && c != '\\' && c != '(' && c != ')') {
        return format!("({s})");
    }
    let mut hex = String::from("<FEFF");
    for unit in s.encode_utf16() {
        hex.push_str(&format!("{unit:04X}"));
    }
    hex.push('>');
    hex
}

fn trans_page(trans: Option<&str>, dur: Option<f32>) -> String {
    let mut s = String::from("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792]");
    if let Some(t) = trans {
        s.push_str(" /Trans ");
        s.push_str(t);
    }
    if let Some(d) = dur {
        s.push_str(&format!(" /Dur {}", num(d)));
    }
    s.push_str(">>");
    s
}

fn simple_pdf(pages: usize, extra: impl Fn(usize) -> String) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", i + 3)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", kids.join(" ")));
    for i in 0..pages {
        objs.push(extra(i));
    }
    common::pdf(&objs)
}

fn deck_bytes() -> Vec<u8> {
    let durs = [0.25, 2.0, -1.0, 0.0, 0.001, 0.5, 1.2, 0.01, 3.0, 0.8, 0.3, 0.6, 9.0];
    let trans = [
        "<< /S /Fade /D 1.5 /Di 0 >>",
        "<< /S /Split /D 0.8 /Dm /H /M /I /Di 90 >>",
        "<< /S /Blinds /D 0.6 /Dm /V /Di 180 >>",
        "<< /S /Box /D 0.5 /M /O /Di 270 >>",
        "<< /S /Wipe /D 0.04 /Di 315 >>",
        "<< /S /Dissolve /D 0.3 /Di 0 >>",
        "<< /S /Glitter /D 0.2 /Di 270 >>",
        "<< /S /R /D 5 /Di 0 >>",
        "<< /S /Fly /D 0.7 /SS 0.5 /B true /M /I /Di /None >>",
        "<< /S /Push /D 0.9 /Di 180 /M /O >>",
        "<< /S /Cover /D 0.4 /Di 270 >>",
        "<< /S /Uncover /D 0.35 /Di 90 >>",
    ];
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /PageMode /FullScreen /ViewerPreferences << /NonFullScreenPageMode /UseOutlines >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 13 >>".to_string(),
    ];
    for i in 0..13 {
        let t = if i < trans.len() { Some(trans[i]) } else { None };
        let d = if durs[i] < 0.0 { None } else { Some(durs[i]) };
        objs.push(trans_page(t, d));
    }
    common::pdf(&objs)
}

// ---------------------------------------------------------------------------------------------
// 1. presentation
// ---------------------------------------------------------------------------------------------

const PRESENTATION_BUG: &str = "dur_starts_during_transition";
const PRESENTATION_HOST: &str = "presentation";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PresentationAction {
    Enter { page: u8 },
    Exit,
    Next,
    Prev,
    First,
    Last,
    GoTo { page: u8, use_transition: bool },
    PageReady { page: u8 },
    AdvanceClock { delta: u32 },
    TogglePause,
    PointerMoved,
    HudHover { hovered: bool },
    SetReducedMotion { reduced: bool },
    SampleTransition,
    PrevAtZero,
    NextAtLast,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SampleOut {
    pub style: String,
    pub duration_ms: u64,
    pub masked: bool,
    pub old_only_at_zero: bool,
    pub new_only_at_one: bool,
    pub done_at_one: bool,
    pub mask_exact: bool,
    pub ok: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PresentationInv {
    pub page_in_range: bool,
    pub waiting_deadline: bool,
    pub dur_after_transition: bool,
    pub dur_not_paused: bool,
    pub reduced_motion: bool,
    pub sample_ok: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PresentationBoot {
    pub page_count: usize,
    pub page_mode: String,
    pub non_full_screen: String,
    pub deck_ok: bool,
    pub reorder_ok: bool,
    pub reduced_ok: bool,
    pub sample_ok: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PresentationGot {
    pub current: usize,
    pub page_count: usize,
    pub phase: String,
    pub target: Option<usize>,
    pub deadline: Option<u64>,
    pub started: Option<u64>,
    pub duration_ms: Option<u64>,
    pub auto_at: Option<u64>,
    pub auto_duration_ms: Option<u64>,
    pub now: u64,
    pub wake: Option<u64>,
    pub paused: bool,
    pub reduced: bool,
    pub progress: Option<f32>,
    pub transition_progress: Option<f32>,
    pub effects: Vec<String>,
    pub external: Option<String>,
    pub sample: Option<SampleOut>,
    pub boot: PresentationBoot,
    pub inv: PresentationInv,
}

type Expectations = Vec<(Option<TransitionStyle>, Option<f32>)>;

fn deck_expectations() -> Expectations {
    vec![
        (Some(TransitionStyle::Fade), Some(0.25)),
        (Some(TransitionStyle::Split), Some(2.0)),
        (Some(TransitionStyle::Blinds), None),
        (Some(TransitionStyle::Box), Some(0.0)),
        (Some(TransitionStyle::Wipe), Some(0.001)),
        (Some(TransitionStyle::Dissolve), Some(0.5)),
        (Some(TransitionStyle::Glitter), Some(1.2)),
        (Some(TransitionStyle::Replace), Some(0.01)),
        (Some(TransitionStyle::Fly), Some(3.0)),
        (Some(TransitionStyle::Push), Some(0.8)),
        (Some(TransitionStyle::Cover), Some(0.3)),
        (Some(TransitionStyle::Uncover), Some(0.6)),
        (None, Some(9.0)),
    ]
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.0001
}

fn effect_name(e: &PresentationEffect) -> String {
    match e {
        PresentationEffect::EnterFullScreen => "enter-fullscreen".into(),
        PresentationEffect::ExitFullScreen { .. } => "exit-fullscreen".into(),
        PresentationEffect::PreRender { .. } => "prerender".into(),
        PresentationEffect::StartTransition { .. } => "start-transition".into(),
        PresentationEffect::SnapToPage { .. } => "snap".into(),
        PresentationEffect::FinishTransition { .. } => "finish-transition".into(),
        PresentationEffect::HudVisible(_) => "hud".into(),
        PresentationEffect::WakeAt { .. } => "wake".into(),
        PresentationEffect::ExternalNamed(_) => "external-named".into(),
    }
}

fn sample_plan(plan: &TransitionPlan) -> SampleOut {
    let replace = plan.style() == TransitionStyle::Replace;
    let f0 = plan.sample(0.0);
    let old_only_at_zero = if replace {
        f0.layers[0].is_none() && f0.layers[1].is_some()
    } else {
        f0.layers[0].is_some() && f0.layers[1].is_none()
    };
    let f1 = plan.sample(1.0);
    let new_only_at_one = f1.layers[0].is_none() && f1.layers[1].is_some();
    let done_at_one = f1.done && (f1.progress - 1.0).abs() <= 0.0001;
    let mut mid_ok = true;
    for t in [0.25_f32, 0.5, 0.75] {
        let f = plan.sample(t);
        for layer in f.layers.iter().flatten() {
            if !layer.offset[0].is_finite() || !layer.offset[1].is_finite() || !layer.scale.is_finite() || !layer.opacity.is_finite() || layer.rect.w < 0.0 {
                mid_ok = false;
            }
        }
        if f.done && !replace {
            mid_ok = false;
        }
    }
    let masked = plan.mask().is_some();
    let mut mask_exact = true;
    if let Some(mask) = plan.mask() {
        let (w, h) = (32_u32, 24_u32);
        let mut old = vec![0_u8; (w * h * 4) as usize];
        let mut new = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                old[i] = 10;
                old[i + 1] = 20;
                old[i + 2] = 30;
                old[i + 3] = 255;
                new[i] = (x as u8).wrapping_mul(7);
                new[i + 1] = (y as u8).wrapping_mul(9);
                new[i + 2] = 200;
                new[i + 3] = 255;
            }
        }
        let mut dst = old.clone();
        let mut prev = -1.0_f32;
        for t in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            mask.apply_delta_rgba(&mut dst, &new, w, h, prev, t);
            prev = t;
        }
        mask_exact = dst == new;
    }
    let ok = old_only_at_zero && new_only_at_one && done_at_one && mid_ok && mask_exact;
    SampleOut { style: plan.style().as_pdf_name().into(), duration_ms: plan.duration_ms(), masked, old_only_at_zero, new_only_at_one, done_at_one, mask_exact, ok }
}

fn sample_page(spec: PageTransition, reduced: bool, page: usize) -> SampleOut {
    let plan = TransitionPlan::new(
        spec,
        reduced,
        page.saturating_sub(1),
        page,
        [800.0, 600.0],
        reader_core::transition::RectF::new(0.0, 0.0, 800.0, 600.0),
        reader_core::transition::RectF::new(0.0, 0.0, 800.0, 600.0),
    );
    sample_plan(&plan)
}

fn zero_travel(layer: &LayerPlan) -> bool {
    layer.offset == [0.0, 0.0] && (layer.scale - 1.0).abs() <= 0.0001 && layer.clip_count == 0
}

fn reduced_plan_ok(spec: PageTransition, page: usize) -> bool {
    let effective = spec.effective(true);
    if !matches!(effective.style, TransitionStyle::Replace | TransitionStyle::Fade) || effective.duration_ms() > 150 {
        return false;
    }
    let plan = TransitionPlan::new(
        spec,
        true,
        page.saturating_sub(1),
        page,
        [800.0, 600.0],
        reader_core::transition::RectF::new(0.0, 0.0, 800.0, 600.0),
        reader_core::transition::RectF::new(0.0, 0.0, 800.0, 600.0),
    );
    if !matches!(plan.style(), TransitionStyle::Replace | TransitionStyle::Fade) || plan.duration_ms() > 150 || plan.mask().is_some() {
        return false;
    }
    for t in [0.0_f32, 0.5, 1.0] {
        let frame = plan.sample(t);
        for layer in frame.layers.iter().flatten() {
            if !zero_travel(layer) {
                return false;
            }
        }
    }
    true
}

fn deck_boot(doc: &Document, pages: &[PagePresentation]) -> PresentationBoot {
    let info = doc.info();
    let mut deck_ok = doc.page_count() == 13;
    let exp = deck_expectations();
    for (i, (style, dur)) in exp.iter().enumerate() {
        let p = doc.page_presentation(i);
        match (style, p.transition) {
            (Some(s), Some(t)) if t.style == *s => {}
            (None, None) => {}
            _ => deck_ok = false,
        }
        if let Some(d) = dur {
            if p.duration != Some(*d) {
                deck_ok = false;
            }
        } else if p.duration.is_some() {
            deck_ok = false;
        }
        if let Some(t) = p.transition {
            if t.style == TransitionStyle::Fly && i == 8 && (!close(t.scale, 0.5) || !t.opaque || t.direction != TransitionDirection::None || t.motion != TransitionMotion::Inward) {
                deck_ok = false;
            }
            if i == 9 && (t.direction != TransitionDirection::Degrees(180) || t.motion != TransitionMotion::Outward) {
                deck_ok = false;
            }
            if i == 4 && t.direction != TransitionDirection::Degrees(315) {
                deck_ok = false;
            }
        }
    }
    let mut reorder_ok = false;
    let picks = vec![
        Pick { source: 0, page: 11, rotate: 0 },
        Pick { source: 0, page: 0, rotate: 0 },
        Pick { source: 0, page: 6, rotate: 0 },
        Pick { source: 0, page: 12, rotate: 0 },
    ];
    if let Ok(mut editor) = edit::open(Arc::new(Bytes::Owned(deck_bytes())), None, None)
        && editor.apply(Op::SetPages { picks, options: Default::default() }).is_ok()
    {
        let mut out = Vec::new();
        if editor.save_to(&mut out, &SaveOptions::default()).is_ok()
            && let Ok(saved) = Document::from_bytes(out, None)
        {
            let expected = [(TransitionStyle::Uncover, Some(0.6_f32)), (TransitionStyle::Fade, Some(0.25)), (TransitionStyle::Glitter, Some(1.2)), (TransitionStyle::Replace, Some(9.0))];
            reorder_ok = saved.page_count() == 4;
            for (i, (style, dur)) in expected.iter().enumerate() {
                let p = saved.page_presentation(i);
                let style_ok = p.transition.map(|t| t.style == *style).unwrap_or(*style == TransitionStyle::Replace);
                if !style_ok || p.duration != *dur {
                    reorder_ok = false;
                }
            }
        }
    }
    let mut reduced_ok = true;
    let mut sample_ok = true;
    for (i, page) in pages.iter().enumerate() {
        if let Some(spec) = page.transition
            && !reduced_plan_ok(spec, i)
        {
            reduced_ok = false;
        }
        let spec = page.transition.unwrap_or_default();
        if !sample_page(spec, false, i).ok {
            sample_ok = false;
        }
    }
    PresentationBoot {
        page_count: doc.page_count(),
        page_mode: format!("{:?}", info.page_mode),
        non_full_screen: format!("{:?}", info.non_full_screen_page_mode),
        deck_ok,
        reorder_ok,
        reduced_ok,
        sample_ok,
    }
}

pub struct DeckApp {
    _doc: Document,
    p: Presentation,
    pages: Vec<PagePresentation>,
    now: u64,
    bug: bool,
    bug_deadline: Option<u64>,
    premature: bool,
    effects: Vec<String>,
    sample: Option<SampleOut>,
    boot: PresentationBoot,
    wake: Option<u64>,
    reduced: bool,
    dur_while_paused: bool,
}

/// The phase name, target page, waiting deadline, transition start and duration, and the
/// auto-advance time.
type PhaseParts = (String, Option<usize>, Option<u64>, Option<u64>, Option<u64>, Option<u64>);

impl DeckApp {
    fn phase_parts(&self) -> PhaseParts {
        match self.p.phase() {
            PresentationPhase::Inactive => ("inactive".into(), None, None, None, None, None),
            PresentationPhase::WaitingReady { to, deadline_ms, .. } => ("waiting_ready".into(), Some(*to), Some(*deadline_ms), None, None, None),
            PresentationPhase::Transitioning { to, started_ms, duration_ms, .. } => ("transitioning".into(), Some(*to), None, Some(*started_ms), Some(*duration_ms), None),
            PresentationPhase::Displaying { page, auto_advance_at_ms, auto_advance_duration_ms, .. } => {
                ("displaying".into(), Some(*page), None, None, None, auto_advance_at_ms.zip(*auto_advance_duration_ms).map(|(a, _)| a))
            }
        }
    }

    fn sample_current(&self) -> SampleOut {
        let spec = match self.p.phase() {
            PresentationPhase::Transitioning { transition, .. } | PresentationPhase::WaitingReady { transition, .. } => *transition,
            _ => self.pages.get(self.p.current_page()).and_then(|p| p.transition).unwrap_or_default(),
        };
        sample_page(spec, self.reduced, self.p.current_page())
    }

    fn snapshot(&self) -> PresentationGot {
        let (phase, target, deadline, started, duration_ms, auto_at) = self.phase_parts();
        let auto_duration = match self.p.phase() {
            PresentationPhase::Displaying { auto_advance_duration_ms, .. } => *auto_advance_duration_ms,
            _ => None,
        };
        let progress = self.p.auto_advance_progress(self.now);
        let transition_progress = self.p.transition_progress(self.now);
        let current = self.p.current_page();
        let page_count = self.pages.len();
        let waiting_deadline = phase != "waiting_ready" || deadline.is_some_and(|d| self.now < d);
        let sample_ok = self.sample.as_ref().map(|s| s.ok).unwrap_or(true) && self.boot.sample_ok;
        PresentationGot {
            current,
            page_count,
            phase,
            target,
            deadline,
            started,
            duration_ms,
            auto_at,
            auto_duration_ms: auto_duration,
            now: self.now,
            wake: self.wake,
            paused: self.p.is_paused(),
            reduced: self.reduced,
            progress,
            transition_progress,
            effects: self.effects.clone(),
            external: None,
            sample: self.sample.clone(),
            boot: self.boot.clone(),
            inv: PresentationInv {
                page_in_range: current < page_count,
                waiting_deadline,
                dur_after_transition: !self.premature,
                dur_not_paused: !self.dur_while_paused,
                reduced_motion: !self.reduced || self.boot.reduced_ok,
                sample_ok,
            },
        }
    }

    fn run(&mut self, event: PresentationEvent, now: u64) -> Vec<PresentationEffect> {
        let fx = self.p.step(event, now);
        self.effects = fx.iter().map(effect_name).collect();
        for e in &fx {
            if let PresentationEffect::StartTransition { to, .. } = e
                && self.bug
                && let Some(dur) = self.pages.get(*to).and_then(|p| p.duration_secs())
            {
                self.bug_deadline = Some(now.saturating_add((f64::from(dur) * 1000.0).round() as u64));
            }
        }
        self.wake = match self.p.phase() {
            PresentationPhase::WaitingReady { deadline_ms, .. } => Some(*deadline_ms),
            PresentationPhase::Transitioning { started_ms, duration_ms, .. } => Some(started_ms.saturating_add(*duration_ms)),
            PresentationPhase::Displaying { auto_advance_at_ms, .. } => *auto_advance_at_ms,
            PresentationPhase::Inactive => None,
        };
        if let Some(b) = self.bug_deadline {
            self.wake = Some(self.wake.map_or(b, |a| a.min(b)));
        }
        fx
    }
}

pub struct DeckHost;

impl Host for DeckHost {
    type App = DeckApp;
    type Action = PresentationAction;
    type Reply = PresentationGot;
    type Snap = PresentationGot;

    fn open(&self, ctx: &HostCtx) -> Result<DeckApp, Failure> {
        let doc = common::ok("presentation/open", Document::from_bytes(deck_bytes(), None))?;
        let pages: Vec<PagePresentation> = (0..doc.page_count()).map(|i| doc.page_presentation(i)).collect();
        let boot = deck_boot(&doc, &pages);
        let config = PresentationConfig { page_count: doc.page_count(), reduced_motion: false, loop_at_end: false, hold_ready_ms: 150, hud_hide_ms: 2500 };
        let p = Presentation::new(config, pages.clone(), doc.info().non_full_screen_page_mode);
        Ok(DeckApp {
            _doc: doc,
            p,
            pages,
            now: 0,
            bug: ctx.bug.as_deref() == Some(PRESENTATION_BUG),
            bug_deadline: None,
            premature: false,
            effects: Vec::new(),
            sample: None,
            boot,
            wake: None,
            reduced: false,
            dur_while_paused: false,
        })
    }

    fn act(&self, app: &mut DeckApp, action: PresentationAction, _ctx: &HostCtx) -> Result<PresentationGot, Failure> {
        let now = app.now;
        app.sample = None;
        match action {
            PresentationAction::Enter { page } => {
                app.run(PresentationEvent::Enter { page: page as usize }, now);
            }
            PresentationAction::Exit => {
                app.run(PresentationEvent::Exit, now);
            }
            PresentationAction::Next => {
                app.bug_deadline = None;
                app.run(PresentationEvent::Next, now);
            }
            PresentationAction::Prev => {
                app.bug_deadline = None;
                app.run(PresentationEvent::Prev, now);
            }
            PresentationAction::First => {
                app.bug_deadline = None;
                app.run(PresentationEvent::First, now);
            }
            PresentationAction::Last => {
                app.bug_deadline = None;
                app.run(PresentationEvent::Last, now);
            }
            PresentationAction::GoTo { page, use_transition } => {
                app.bug_deadline = None;
                app.run(PresentationEvent::GoTo { page: page as usize, use_transition }, now);
            }
            PresentationAction::PageReady { page } => {
                app.run(PresentationEvent::PageReady { page: page as usize }, now);
            }
            PresentationAction::AdvanceClock { delta } => {
                let before_page = app.p.current_page();
                let was_displaying = matches!(app.p.phase(), PresentationPhase::Displaying { .. });
                let was_paused = app.p.is_paused();
                app.now = app.now.saturating_add(delta as u64);
                app.run(PresentationEvent::Tick, app.now);
                if was_paused && was_displaying && app.p.current_page() != before_page {
                    app.dur_while_paused = true;
                }
            }
            PresentationAction::TogglePause => {
                app.run(PresentationEvent::TogglePause, now);
            }
            PresentationAction::PointerMoved => {
                app.run(PresentationEvent::PointerMoved, now);
            }
            PresentationAction::HudHover { hovered } => {
                app.run(PresentationEvent::HudHover(hovered), now);
            }
            PresentationAction::SetReducedMotion { reduced } => {
                app.reduced = reduced;
                app.run(PresentationEvent::SetReducedMotion(reduced), now);
            }
            PresentationAction::SampleTransition => app.sample = Some(app.sample_current()),
            PresentationAction::PrevAtZero => {
                if !app.p.is_active() {
                    app.run(PresentationEvent::Enter { page: 0 }, now);
                }
                app.run(PresentationEvent::GoTo { page: 0, use_transition: false }, now);
                app.run(PresentationEvent::Prev, now);
                app.effects.clear();
            }
            PresentationAction::NextAtLast => {
                if !app.p.is_active() {
                    app.run(PresentationEvent::Enter { page: 0 }, now);
                }
                let last = app.pages.len().saturating_sub(1);
                app.run(PresentationEvent::GoTo { page: last, use_transition: false }, now);
                app.run(PresentationEvent::Next, now);
                app.effects.clear();
            }
        }
        if app.bug
            && let Some(at) = app.bug_deadline
            && app.now >= at
            && matches!(app.p.phase(), PresentationPhase::Transitioning { .. })
        {
            app.premature = true;
            app.bug_deadline = None;
            app.run(PresentationEvent::Next, app.now);
        }
        Ok(app.snapshot())
    }

    fn observe(&self, app: &DeckApp, _ctx: &HostCtx) -> Option<PresentationGot> {
        Some(app.snapshot())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeckState {
    pub last_page: usize,
    pub last_phase: String,
    pub last_paused: bool,
    pub paused_progress: Option<f32>,
}

pub struct PresentationTest;

impl Test for PresentationTest {
    type State = DeckState;
    type Action = PresentationAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "presentation".into(),
            description: Some("Real /Trans and /Dur deck: the presentation machine, transitions sampled and masked, pause/resume, Reduce Motion, reorder-save".into()),
            max_steps: Some(36),
            bug: Some(PRESENTATION_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(PRESENTATION_HOST, DeckHost)
    }

    fn state(&self) -> DeckState {
        DeckState::default()
    }

    fn choices(&self, w: &World<'_, DeckState>) -> Vec<Choice<PresentationAction>> {
        let got: PresentationGot = serde_json::from_value(w.snapshot(PRESENTATION_HOST).cloned().unwrap_or_default()).unwrap_or_default();
        let count = got.page_count.max(1);
        let mut c = Vec::new();
        if got.phase == "waiting_ready"
            && let Some(to) = got.target
        {
            c.push(Choice::exact(PresentationAction::PageReady { page: to as u8 }).weight(14));
        }
        c.push(Choice::exact(PresentationAction::Enter { page: (got.current as u8) % count as u8 }).weight(2));
        c.push(Choice::exact(PresentationAction::Next).weight(6));
        c.push(Choice::exact(PresentationAction::Prev).weight(5));
        c.push(Choice::exact(PresentationAction::First).weight(3));
        c.push(Choice::exact(PresentationAction::Last).weight(3));
        c.push(Choice::exact(PresentationAction::PrevAtZero).weight(8));
        c.push(Choice::exact(PresentationAction::NextAtLast).weight(4));
        let next = ((got.current + 1) % count) as u8;
        c.push(Choice::exact(PresentationAction::GoTo { page: next, use_transition: true }).weight(10));
        c.push(Choice::exact(PresentationAction::GoTo { page: (got.current as u8) % count as u8, use_transition: true }).weight(3));
        c.push(Choice::generated("goto", g::object([("GoTo", g::object([("page", g::int(0, count as i64)), ("use_transition", g::boolean())]))])).weight(4));
        c.push(Choice::exact(PresentationAction::SampleTransition).weight(6));
        c.push(Choice::exact(PresentationAction::TogglePause).weight(4));
        c.push(Choice::exact(PresentationAction::PointerMoved).weight(2));
        c.push(Choice::exact(PresentationAction::HudHover { hovered: true }).weight(1));
        c.push(Choice::exact(PresentationAction::HudHover { hovered: false }).weight(1));
        c.push(Choice::exact(PresentationAction::SetReducedMotion { reduced: true }).weight(3));
        c.push(Choice::exact(PresentationAction::SetReducedMotion { reduced: false }).weight(3));
        c.push(Choice::exact(PresentationAction::Exit).weight(2));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 1 }).weight(4));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 50 }).weight(3));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 150 }).weight(4));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 500 }).weight(4));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 2500 }).weight(3));
        c.push(Choice::exact(PresentationAction::AdvanceClock { delta: 4000 }).weight(3));
        if let Some(wake) = got.wake {
            let delta = wake.saturating_sub(got.now).min(120_000) as u32;
            c.push(Choice::exact(PresentationAction::AdvanceClock { delta }).weight(16));
        }
        c
    }

    fn act(&self, w: &mut World<'_, DeckState>, action: PresentationAction) -> Result<(), Failure> {
        w.send(PRESENTATION_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, DeckState>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let action: PresentationAction = sent.decode()?;
        let got: PresentationGot = serde_json::from_value(reply).map_err(|e| Failure::assert("presentation/reply", e.to_string()))?;
        let before_page = w.state.last_page;
        let before_phase = w.state.last_phase.clone();
        let before_paused = w.state.last_paused;

        if got.boot.page_count != 13 {
            return Err(Failure::assert("presentation/boot", format!("{} pages", got.boot.page_count)));
        }
        expect_eq!("presentation/page-mode", got.boot.page_mode.as_str(), "Some(FullScreen)");
        expect_eq!("presentation/non-full-screen", got.boot.non_full_screen.as_str(), "Some(UseOutlines)");
        if !got.boot.deck_ok {
            return Err(Failure::assert("presentation/trans-dur", "the deck's /Trans or /Dur was read wrong"));
        }
        if !got.boot.reorder_ok {
            return Err(Failure::assert("presentation/reorder", "a page reorder did not carry /Trans and /Dur"));
        }
        if !got.boot.reduced_ok {
            return Err(Failure::assert("presentation/reduced-plan", "a Reduce Motion plan travels, scales or clips"));
        }
        if !got.boot.sample_ok {
            return Err(Failure::assert("presentation/sample", "a deck transition failed its samples"));
        }

        match &action {
            PresentationAction::Next if before_page + 1 == got.page_count => {
                expect_eq!("presentation/no-wrap", got.current, before_page);
            }
            PresentationAction::PrevAtZero => {
                expect_eq!("presentation/prev-boundary", (got.current, got.target.unwrap_or(0)), (0, 0));
            }
            PresentationAction::NextAtLast => {
                let last = got.page_count - 1;
                expect_eq!("presentation/next-boundary", (got.current, got.target.unwrap_or(last)), (last, last));
            }
            PresentationAction::SampleTransition => {
                let s = got.sample.as_ref().ok_or_else(|| Failure::assert("presentation/sample", "no sample"))?;
                expect_eq!("presentation/sample-t0", s.old_only_at_zero, true);
                expect_eq!("presentation/sample-t1", s.new_only_at_one && s.done_at_one, true);
                expect_eq!("presentation/sample-mask", s.mask_exact, true);
            }
            PresentationAction::TogglePause => {
                if before_paused {
                    if let Some(p) = w.state.paused_progress {
                        let now = got.progress.unwrap_or(p);
                        if now > p + 0.02 {
                            return Err(Failure::assert("presentation/pause-progress", format!("{now} after resume, {p} at pause")));
                        }
                    }
                    w.state.paused_progress = None;
                } else {
                    w.state.paused_progress = got.progress;
                }
            }
            PresentationAction::AdvanceClock { .. } if before_phase == "displaying" && before_paused && got.current != before_page => {
                return Err(Failure::assert("presentation/dur-paused", format!("page {} -> {} while paused", before_page, got.current)));
            }
            _ => {}
        }
        if got.reduced
            && let Some(s) = got.sample.as_ref()
        {
            if s.style != "R" && s.style != "Fade" {
                return Err(Failure::assert("presentation/reduced-plan", format!("style {}", s.style)));
            }
            if s.duration_ms > 150 {
                return Err(Failure::assert("presentation/reduced-plan", format!("{} ms", s.duration_ms)));
            }
        }
        if got.current >= got.page_count {
            return Err(Failure::assert("presentation/page-range", format!("{} of {}", got.current, got.page_count)));
        }
        w.state.last_page = got.current;
        w.state.last_phase = got.phase;
        w.state.last_paused = got.paused;
        Ok(())
    }

    fn check(&self, w: &World<'_, DeckState>) -> Result<(), Failure> {
        let Some(value) = w.snapshot(PRESENTATION_HOST) else { return Ok(()) };
        let got: PresentationGot = serde_json::from_value(value.clone()).map_err(|e| Failure::assert("presentation/snapshot", e.to_string()))?;
        for (name, ok) in [
            ("presentation/page-range", got.inv.page_in_range),
            ("presentation/waiting-deadline", got.inv.waiting_deadline),
            ("presentation/dur-after-transition", got.inv.dur_after_transition),
            ("presentation/dur-paused", got.inv.dur_not_paused),
            ("presentation/reduced-plan", got.inv.reduced_motion),
            ("presentation/sample", got.inv.sample_ok),
        ] {
            if !ok {
                return Err(Failure::assert(name, format!("page {}, phase {}, now {}, deadline {:?}", got.current, got.phase, got.now, got.deadline)));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// 2. named_actions
// ---------------------------------------------------------------------------------------------

const NAMED_BUG: &str = "prev_wraps_to_last";
const NAMED_HOST: &str = "named-actions";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum NamedActionStep {
    Named { link: u8 },
    Chain { link: u8 },
    Direct { which: u8 },
    PageReady { page: u8 },
    AdvanceClock { delta: u32 },
    GoTo { page: u8 },
    PrevAtZero,
    NextAtLast,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LinkInfo {
    pub name: String,
    pub kind: String,
    pub next: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FixtureInfo {
    pub pages: usize,
    pub open_ok: bool,
    pub links: usize,
    pub next_max: usize,
    pub bounds_ok: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PageInfo {
    pub style: String,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamedInv {
    pub prev_zero: bool,
    pub next_last: bool,
    pub first_zero: bool,
    pub last_last: bool,
    pub chain_bounded: bool,
    pub zero_page: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamedGot {
    pub current: usize,
    pub page_count: usize,
    pub before_page: usize,
    pub before_phase: String,
    pub before_target: Option<usize>,
    pub phase: String,
    pub target: Option<usize>,
    pub transition_style: Option<String>,
    pub transition_duration_ms: Option<u64>,
    pub effects: Vec<String>,
    pub external: Option<String>,
    pub links: Vec<LinkInfo>,
    pub pages: Vec<PageInfo>,
    pub fixtures: Vec<FixtureInfo>,
    pub inv: NamedInv,
}

fn named_pdf(pages: usize, links: &[String]) -> Vec<u8> {
    let base_annot = 3 + pages;
    let base_action = base_annot + links.len();
    let aref = |i: usize| format!("{} 0 R", base_action + i);
    let mut actions: Vec<String> = links.to_vec();
    let chain_start = actions.len();
    actions.push(format!("<< /S /Named /N /NextPage /Next {} >>", aref(chain_start + 1)));
    actions.push(format!("<< /S /Named /N /LastPage /Next {} >>", aref(chain_start + 2)));
    actions.push("<< /S /Named /N /FirstPage >>".to_string());
    let deep_start = actions.len();
    for i in 0..20 {
        let next = if i + 1 < 20 { format!(" /Next {}", aref(deep_start + i + 1)) } else { String::new() };
        actions.push(format!("<< /S /Named /N /NextPage{next} >>"));
    }
    let cycle_start = actions.len();
    actions.push(format!("<< /S /Named /N /NextPage /Next {} >>", aref(cycle_start + 1)));
    actions.push(format!("<< /S /Named /N /LastPage /Next {} >>", aref(cycle_start)));

    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", (0..pages).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ")),
    ];
    for i in 0..pages {
        let extra = if i == 0 && !links.is_empty() {
            let annots: Vec<String> = (0..links.len()).map(|j| format!("{} 0 R", base_annot + j)).collect();
            format!(" /Annots [{}]", annots.join(" "))
        } else if i > 0 {
            match i % 4 {
                1 => " /Trans << /S /Fade /D 0.5 >>",
                2 => " /Trans << /S /Wipe /D 0.3 /Di 90 >>",
                3 => " /Trans << /S /Push /D 0.4 /Di 180 >>",
                _ => " /Trans << /S /Cover /D 0.2 /Di 270 >>",
            }
            .to_string()
        } else {
            String::new()
        };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792]{extra} >>"));
    }
    for j in 0..links.len() {
        objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [0 {} 300 {}] /A {} 0 R >>", j * 24, j * 24 + 20, base_action + j));
    }
    for a in actions {
        objs.push(a);
    }
    common::pdf(&objs)
}

fn action_label(target: &LinkTarget) -> (String, String) {
    match target {
        LinkTarget::Named(n) => (n.as_pdf_name().to_string(), "named".into()),
        other => (format!("{other:?}"), "other".into()),
    }
}

fn bounds_ok(count: usize) -> bool {
    let prev = NamedAction::PrevPage.target_page(0, count);
    let next = NamedAction::NextPage.target_page(0, count);
    let first = NamedAction::FirstPage.target_page(0, count);
    let last = NamedAction::LastPage.target_page(0, count);
    if count == 0 {
        return prev.is_none() && next.is_none() && first.is_none() && last.is_none();
    }
    let next_ok = if count > 1 { next == Some(1) } else { next.is_none() };
    let last_ok = if count > 1 { last == Some(count - 1) } else { last.is_none() };
    prev.is_none()
        && first.is_none()
        && next_ok
        && last_ok
        && NamedAction::NextPage.target_page(count - 1, count).is_none()
        && NamedAction::LastPage.target_page(count - 1, count).is_none()
        && (count < 2 || NamedAction::PrevPage.target_page(1, count) == Some(0))
}

pub struct NamedApp {
    _doc: Document,
    links: Vec<reader_core::outline::PageLink>,
    pres: Presentation,
    now: u64,
    bug: bool,
    last_external: Option<String>,
    effects: Vec<String>,
    fixtures: Vec<FixtureInfo>,
    pages: Vec<PageInfo>,
    links_info: Vec<LinkInfo>,
    page_count: usize,
    before_page: usize,
    before_phase: String,
    before_target: Option<usize>,
}

impl NamedApp {
    fn snapshot(&self) -> NamedGot {
        let (phase, target, style, duration) = match self.pres.phase() {
            PresentationPhase::WaitingReady { to, transition, .. } | PresentationPhase::Transitioning { to, transition, .. } => {
                ("navigating".to_string(), Some(*to), Some(transition.style.as_pdf_name().to_string()), Some(transition.duration_ms()))
            }
            PresentationPhase::Displaying { .. } => ("displaying".into(), None, None, None),
            PresentationPhase::Inactive => ("inactive".into(), None, None, None),
        };
        NamedGot {
            current: self.pres.current_page(),
            page_count: self.page_count,
            before_page: self.before_page,
            before_phase: self.before_phase.clone(),
            before_target: self.before_target,
            phase,
            target,
            transition_style: style,
            transition_duration_ms: duration,
            effects: self.effects.clone(),
            external: self.last_external.clone(),
            links: self.links_info.clone(),
            pages: self.pages.clone(),
            fixtures: self.fixtures.clone(),
            inv: NamedInv {
                prev_zero: NamedAction::PrevPage.target_page(0, self.page_count).is_none(),
                next_last: NamedAction::NextPage.target_page(self.page_count.saturating_sub(1), self.page_count).is_none(),
                first_zero: NamedAction::FirstPage.target_page(0, self.page_count).is_none(),
                last_last: NamedAction::LastPage.target_page(self.page_count.saturating_sub(1), self.page_count).is_none(),
                chain_bounded: self.links_info.iter().all(|l| l.next.len() <= 32),
                zero_page: bounds_ok(0),
            },
        }
    }
}

pub struct NamedHost;

impl Host for NamedHost {
    type App = NamedApp;
    type Action = NamedActionStep;
    type Reply = NamedGot;
    type Snap = NamedGot;

    fn open(&self, ctx: &HostCtx) -> Result<NamedApp, Failure> {
        // The engine refuses a document with no pages, which is itself the 0-page boundary: the
        // fixture is real, and the named-action table is still checked for count 0.
        let zero = simple_pdf(0, |_| unreachable!());
        let zero_pages = Document::from_bytes(zero, None).map(|d| d.page_count()).unwrap_or(0);
        if zero_pages != 0 {
            return Err(Failure::assert("named-actions/zero-page", "a 0-page fixture opened with pages"));
        }
        let names = ["NextPage", "PrevPage", "FirstPage", "LastPage", "Print", "GoBack", "GoForward", "BogusAction"];
        let one_specs: Vec<String> = names.iter().map(|n| format!("<< /S /Named /N /{n} >>")).collect();
        let one = named_pdf(1, &one_specs);
        let one_doc = common::ok("named-actions/one-page", Document::from_bytes(one, None))?;

        let mut specs: Vec<String> = names.iter().map(|n| format!("<< /S /Named /N /{n} >>")).collect();
        specs.push("<< /S /Named /N /NextPage /Next {CHAIN} >>".to_string());
        specs.push("<< /S /Named /N /NextPage /Next {DEEP} >>".to_string());
        specs.push("<< /S /Named /N /NextPage /Next {CYCLE} >>".to_string());
        let bytes = named_pdf(5, &specs);
        let base_action = 3 + 5 + specs.len();
        let chain = base_action + specs.len();
        let deep = chain + 3;
        let cycle = deep + 20;
        let text = String::from_utf8(bytes).unwrap();
        let text = text
            .replace("{CHAIN}", &format!("{chain} 0 R"))
            .replace("{DEEP}", &format!("{deep} 0 R"))
            .replace("{CYCLE}", &format!("{cycle} 0 R"));
        let doc = common::ok("named-actions/open", Document::from_bytes(text.into_bytes(), None))?;
        let raw_links = doc.links(0);
        let mut links = Vec::new();
        let mut links_info = Vec::new();
        for l in &raw_links {
            let (name, kind) = action_label(&l.target);
            let next: Vec<String> = l.next.iter().map(|t| action_label(t).0).collect();
            links_info.push(LinkInfo { name, kind, next });
            links.push(l.clone());
        }
        let mut fixtures = vec![
            FixtureInfo { pages: 0, open_ok: false, links: 0, next_max: 0, bounds_ok: bounds_ok(0) },
            FixtureInfo { pages: one_doc.page_count(), open_ok: true, links: one_doc.links(0).len(), next_max: 0, bounds_ok: bounds_ok(one_doc.page_count()) },
            FixtureInfo { pages: doc.page_count(), open_ok: true, links: links_info.len(), next_max: links_info.iter().map(|l| l.next.len()).max().unwrap_or(0), bounds_ok: bounds_ok(doc.page_count()) },
        ];
        fixtures[2].open_ok = fixtures[2].pages == 5;
        let page_infos: Vec<PageInfo> = (0..doc.page_count())
            .map(|i| {
                let p = doc.page_presentation(i);
                PageInfo { style: p.transition.map(|t| t.style.as_pdf_name().to_string()).unwrap_or_else(|| "R".into()), duration_ms: p.transition.map(|t| t.duration_ms()).unwrap_or(0) }
            })
            .collect();
        let config = PresentationConfig { page_count: 5, reduced_motion: false, loop_at_end: false, ..Default::default() };
        let pages: Vec<PagePresentation> = (0..5).map(|i| doc.page_presentation(i)).collect();
        let mut pres = Presentation::new(config, pages, None);
        pres.step(PresentationEvent::Enter { page: 0 }, 0);
        Ok(NamedApp { _doc: doc, links, pres, now: 0, bug: ctx.bug.as_deref() == Some(NAMED_BUG), last_external: None, effects: Vec::new(), fixtures, pages: page_infos, links_info, page_count: 5, before_page: 0, before_phase: "displaying".into(), before_target: None })
    }

    fn act(&self, app: &mut NamedApp, action: NamedActionStep, _ctx: &HostCtx) -> Result<NamedGot, Failure> {
        app.last_external = None;
        app.effects.clear();
        app.before_page = app.pres.current_page();
        app.before_phase = match app.pres.phase() {
            PresentationPhase::WaitingReady { .. } => "waiting_ready".into(),
            PresentationPhase::Transitioning { .. } => "transitioning".into(),
            PresentationPhase::Displaying { .. } => "displaying".into(),
            PresentationPhase::Inactive => "inactive".into(),
        };
        app.before_target = match app.pres.phase() {
            PresentationPhase::WaitingReady { to, .. } | PresentationPhase::Transitioning { to, .. } => Some(*to),
            _ => None,
        };
        match action {
            NamedActionStep::Named { link } => {
                if let Some(LinkTarget::Named(n)) = app.links.get(link as usize).map(|l| &l.target) {
                    let named = if app.bug && *n == NamedAction::PrevPage && app.pres.current_page() == 0 { NamedAction::LastPage } else { n.clone() };
                    let fx = app.pres.step(PresentationEvent::Named(named), app.now);
                    app.effects = fx.iter().map(effect_name).collect();
                    for e in &fx {
                        if let PresentationEffect::ExternalNamed(n) = e {
                            app.last_external = Some(n.as_pdf_name().to_string());
                        }
                    }
                }
            }
            NamedActionStep::Chain { link } => {
                if let Some(l) = app.links.get(link as usize)
                    && let Some(LinkTarget::Named(n)) = l.next.first()
                {
                    let fx = app.pres.step(PresentationEvent::Named(n.clone()), app.now);
                    app.effects = fx.iter().map(effect_name).collect();
                }
            }
            NamedActionStep::Direct { which } => {
                let table = [
                    NamedAction::NextPage,
                    NamedAction::PrevPage,
                    NamedAction::FirstPage,
                    NamedAction::LastPage,
                    NamedAction::Print,
                    NamedAction::GoBack,
                    NamedAction::GoForward,
                    NamedAction::Custom("BogusAction".into()),
                ];
                let n = table[(which as usize) % table.len()].clone();
                let named = if app.bug && n == NamedAction::PrevPage && app.pres.current_page() == 0 { NamedAction::LastPage } else { n };
                let fx = app.pres.step(PresentationEvent::Named(named), app.now);
                app.effects = fx.iter().map(effect_name).collect();
                for e in &fx {
                    if let PresentationEffect::ExternalNamed(n) = e {
                        app.last_external = Some(n.as_pdf_name().to_string());
                    }
                }
            }
            NamedActionStep::PageReady { page } => {
                let fx = app.pres.step(PresentationEvent::PageReady { page: page as usize }, app.now);
                app.effects = fx.iter().map(effect_name).collect();
            }
            NamedActionStep::AdvanceClock { delta } => {
                app.now = app.now.saturating_add(delta as u64);
                let fx = app.pres.step(PresentationEvent::Tick, app.now);
                app.effects = fx.iter().map(effect_name).collect();
            }
            NamedActionStep::GoTo { page } => {
                let fx = app.pres.step(PresentationEvent::GoTo { page: page as usize, use_transition: false }, app.now);
                app.effects = fx.iter().map(effect_name).collect();
            }
            NamedActionStep::PrevAtZero => {
                app.pres.step(PresentationEvent::GoTo { page: 0, use_transition: false }, app.now);
                let fx = app.pres.step(PresentationEvent::Named(if app.bug { NamedAction::LastPage } else { NamedAction::PrevPage }), app.now);
                app.effects = fx.iter().map(effect_name).collect();
            }
            NamedActionStep::NextAtLast => {
                app.pres.step(PresentationEvent::GoTo { page: 4, use_transition: false }, app.now);
                let fx = app.pres.step(PresentationEvent::Named(NamedAction::NextPage), app.now);
                app.effects = fx.iter().map(effect_name).collect();
            }
        }
        Ok(app.snapshot())
    }

    fn observe(&self, app: &NamedApp, _ctx: &HostCtx) -> Option<NamedGot> {
        Some(app.snapshot())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamedState {
    pub last_page: usize,
    pub last_phase: String,
}

pub struct NamedActionsTest;

impl Test for NamedActionsTest {
    type State = NamedState;
    type Action = NamedActionStep;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "named_actions".into(),
            description: Some("Named actions and /Next chains over real /S /Named link annotations: bounds, exact target page and its /Trans, external names, cycles".into()),
            max_steps: Some(34),
            bug: Some(NAMED_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(NAMED_HOST, NamedHost)
    }

    fn state(&self) -> NamedState {
        NamedState::default()
    }

    fn choices(&self, w: &World<'_, NamedState>) -> Vec<Choice<NamedActionStep>> {
        let got: NamedGot = serde_json::from_value(w.snapshot(NAMED_HOST).cloned().unwrap_or_default()).unwrap_or_default();
        let mut c = Vec::new();
        for (i, l) in got.links.iter().enumerate() {
            let weight = match l.name.as_str() {
                "NextPage" | "PrevPage" => 5,
                "FirstPage" | "LastPage" => 4,
                "Print" | "GoBack" | "GoForward" => 3,
                _ => 3,
            };
            c.push(Choice::exact(NamedActionStep::Named { link: i as u8 }).weight(weight));
        }
        for i in 0..3usize {
            c.push(Choice::exact(NamedActionStep::Chain { link: (got.links.len().saturating_sub(3) + i) as u8 }).weight(4));
        }
        c.push(Choice::exact(NamedActionStep::PrevAtZero).weight(12));
        c.push(Choice::exact(NamedActionStep::NextAtLast).weight(5));
        c.push(Choice::exact(NamedActionStep::GoTo { page: (got.current as u8 + 1) % 5 }).weight(3));
        c.push(Choice::exact(NamedActionStep::GoTo { page: 0 }).weight(3));
        c.push(Choice::exact(NamedActionStep::GoTo { page: 4 }).weight(3));
        if let Some(t) = got.target {
            c.push(Choice::exact(NamedActionStep::PageReady { page: t as u8 }).weight(10));
        }
        for d in [1u32, 150, 500, 2000] {
            c.push(Choice::exact(NamedActionStep::AdvanceClock { delta: d }).weight(4));
        }
        for which in 0..8u8 {
            c.push(Choice::exact(NamedActionStep::Direct { which }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, NamedState>, action: NamedActionStep) -> Result<(), Failure> {
        w.send(NAMED_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, NamedState>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let action: NamedActionStep = sent.decode()?;
        let got: NamedGot = serde_json::from_value(reply).map_err(|e| Failure::assert("named-actions/reply", e.to_string()))?;
        for f in &got.fixtures {
            if (!f.open_ok && f.pages != 0) || !f.bounds_ok {
                return Err(Failure::assert("named-actions/fixture", format!("{f:?}")));
            }
            if f.next_max > 32 {
                return Err(Failure::assert("named-actions/chain-bound", format!("{}", f.next_max)));
            }
        }
        let before = got.before_page;
        let settled = before;
        match &action {
            NamedActionStep::PrevAtZero => {
                expect_eq!("named-actions/prev-boundary", got.current, 0);
            }
            NamedActionStep::NextAtLast => {
                expect_eq!("named-actions/next-boundary", got.current, 4);
            }
            NamedActionStep::Named { link } => {
                let l = got.links.get(*link as usize).cloned().unwrap_or_default();
                let named = NamedAction::from_pdf_name(&l.name);
                let target = named.target_page(before, 5);
                match named {
                    NamedAction::Print | NamedAction::GoBack | NamedAction::GoForward => {
                        expect_eq!("named-actions/external", got.external.as_deref(), Some(l.name.as_str()));
                        expect_eq!("named-actions/external", got.current, settled);
                    }
                    NamedAction::Custom(_) => {
                        expect_eq!("named-actions/custom", got.external, None::<String>);
                        expect_eq!("named-actions/custom", got.current, settled);
                    }
                    _ => {
                        if target.is_none() {
                            expect_eq!("named-actions/boundary", got.current, settled);
                        } else if let Some(t) = target {
                            if got.before_phase == "transitioning" && got.before_target == Some(t) {
                                // The press finishes the in-flight transition to the page it was
                                // already going to and lands there.
                                expect_eq!("named-actions/target-page", got.current, t);
                            } else {
                                let page = got.pages.get(t).cloned().unwrap_or_default();
                                if page.duration_ms > 0 {
                                    expect_eq!(
                                        "named-actions/target-transition",
                                        (got.target, got.transition_style.as_deref(), got.transition_duration_ms),
                                        (Some(t), Some(page.style.as_str()), Some(page.duration_ms))
                                    );
                                } else {
                                    expect_eq!("named-actions/target-page", got.current, t);
                                }
                            }
                        }
                    }
                }
            }
            NamedActionStep::Chain { link } => {
                // The chain runs the first /Next of the link's own action.
                let l = got.links.get(*link as usize).cloned().unwrap_or_default();
                let target = l.next.first().map(|n| NamedAction::from_pdf_name(n)).and_then(|n| n.target_page(before, 5));
                if let Some(t) = target {
                    if got.before_phase == "transitioning" && got.before_target == Some(t) {
                        expect_eq!("named-actions/chain-target", got.current, t);
                    } else {
                        let page = got.pages.get(t).cloned().unwrap_or_default();
                        if page.duration_ms > 0 {
                            expect_eq!(
                                "named-actions/chain-target-transition",
                                (got.target, got.transition_style.as_deref(), got.transition_duration_ms),
                                (Some(t), Some(page.style.as_str()), Some(page.duration_ms))
                            );
                        } else {
                            expect_eq!("named-actions/chain-target", got.current, t);
                        }
                    }
                } else {
                    expect_eq!("named-actions/chain-boundary", got.current, before);
                }
            }
            _ => {}
        }
        if got.current >= got.page_count {
            return Err(Failure::assert("named-actions/page-range", format!("{} of {}", got.current, got.page_count)));
        }
        w.state.last_page = got.current;
        w.state.last_phase = got.phase;
        Ok(())
    }

    fn check(&self, w: &World<'_, NamedState>) -> Result<(), Failure> {
        let Some(value) = w.snapshot(NAMED_HOST) else { return Ok(()) };
        let got: NamedGot = serde_json::from_value(value.clone()).map_err(|e| Failure::assert("named-actions/snapshot", e.to_string()))?;
        for (name, ok) in [
            ("named-actions/prev-boundary", got.inv.prev_zero),
            ("named-actions/next-boundary", got.inv.next_last),
            ("named-actions/first-boundary", got.inv.first_zero),
            ("named-actions/last-boundary", got.inv.last_last),
            ("named-actions/chain-bound", got.inv.chain_bounded),
            ("named-actions/zero-page", got.inv.zero_page),
        ] {
            if !ok {
                return Err(Failure::assert(name, "named-action boundary invariant broken"));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// 3. gotor
// ---------------------------------------------------------------------------------------------

const GOTOR_BUG: &str = "allow_parent_escape_as_same_dir";
const GOTOR_HOST: &str = "gotor";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum GoToRAction {
    Step { index: u8 },
    StepAll,
    StepParent,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GoToRReport {
    pub label: String,
    pub parse: String,
    pub resolution: String,
    pub outside: String,
    pub reason: String,
    pub verify: String,
    pub pages: Option<usize>,
    pub landed: Option<usize>,
    pub top: Option<f32>,
    pub sandboxed: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GoToRCase {
    pub label: String,
    pub expect: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GoToRInv {
    pub hostile_blocked: bool,
    pub nul_blocked: bool,
    pub escapes_outside: bool,
    pub fake_not_pdf: bool,
    pub remote_page: bool,
    pub remote_named: bool,
    pub sandboxed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GoToRGot {
    pub cases: Vec<GoToRCase>,
    pub reports: Vec<GoToRReport>,
    pub inv: GoToRInv,
    pub boot_ok: bool,
    pub boot_detail: String,
}

enum Expect {
    Blocked,
    Outside(Outside),
    NotFound,
    NotPdf,
    Same,
}

struct Case {
    label: &'static str,
    spec: String,
    dest: Option<String>,
    expect: Expect,
}

fn file_dict(entries: &[(&str, &str)]) -> String {
    let mut s = String::from("<< ");
    for (k, v) in entries {
        s.push_str(&format!("/{k} {v} "));
    }
    s.push_str(">>");
    s
}

fn cases() -> Vec<Case> {
    let s = |x: &str| pdf_string(x);
    vec![
        Case { label: "target-explicit-4", spec: s("target.pdf"), dest: Some("[4 /XYZ 0 700 0]".into()), expect: Expect::Same },
        Case { label: "dict-prefers-uf", spec: file_dict(&[("UF", &s("target.pdf")), ("F", &s("other.pdf")), ("Unix", &s("unix.pdf")), ("Mac", &s("mac.pdf")), ("DOS", &s("dos.pdf")), ("FS", "/F")]), dest: Some("[0 /Fit]".into()), expect: Expect::Same },
        Case { label: "named-sec2", spec: s("target.pdf"), dest: Some(s("sec2")), expect: Expect::Same },
        Case { label: "named-legacy", spec: s("target.pdf"), dest: Some("/LegacyDest".into()), expect: Expect::Same },
        Case { label: "nested", spec: s("sub/nested.pdf"), dest: None, expect: Expect::Same },
        Case { label: "parent", spec: s("../outside/secret.pdf"), dest: None, expect: Expect::Outside(Outside::ParentEscape) },
        Case { label: "absolute", spec: s("/etc/passwd.pdf"), dest: None, expect: Expect::Outside(Outside::Absolute) },
        // Only a symbolic link can escape its folder by name; Windows without the privilege
        // makes a file there instead, which is not the case under test.
        #[cfg(unix)]
        Case { label: "symlink", spec: s("escape_link.pdf"), dest: None, expect: Expect::Outside(Outside::Symlink) },
        Case { label: "missing", spec: s("missing.pdf"), dest: None, expect: Expect::NotFound },
        Case { label: "fake", spec: s("fake.pdf"), dest: None, expect: Expect::NotPdf },
        Case { label: "unc-backslash", spec: s(r"\\server\share\a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "unc-forward", spec: s("//server/share/a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "unc-mixed", spec: s(r"\/server/a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "device-question", spec: s(r"\\?\C:\a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "device-nul", spec: s(r"\\.\NUL.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "reserved-con", spec: s("CON.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "reserved-nul", spec: s("NUL.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "reserved-com1", spec: s("COM1.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "exe", spec: s("evil.exe"), dest: None, expect: Expect::Blocked },
        Case { label: "double-ext", spec: s("evil.pdf.exe"), dest: None, expect: Expect::Blocked },
        Case { label: "dot-pdf", spec: s(".pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "http", spec: s("http://a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "file-url", spec: s("file:///a.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "javascript", spec: s("javascript:alert(1).pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "fs-url", spec: file_dict(&[("UF", &s("target.pdf")), ("FS", "/URL")]), dest: None, expect: Expect::Blocked },
        // The link decoder strips control characters from a text string, so a NUL cannot reach
        // the resolver through a PDF name. It is asserted directly against `parse` below.
        Case { label: "nul-byte", spec: "<61002E007000640066>".into(), dest: None, expect: Expect::NotFound },
        Case { label: "bidi", spec: s("\u{202E}secret.pdf"), dest: None, expect: Expect::Blocked },
        Case { label: "ads", spec: s("a.pdf:stream"), dest: None, expect: Expect::Blocked },
    ]
}

fn source_pdf(cases: &[Case]) -> Vec<u8> {
    let base_annot = 4;
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
    ];
    let annots: Vec<String> = (0..cases.len()).map(|i| format!("{} 0 R", base_annot + i)).collect();
    objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] >>", annots.join(" ")));
    for (i, c) in cases.iter().enumerate() {
        let dest = c.dest.as_ref().map(|d| format!(" /D {d}")).unwrap_or_default();
        objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [0 {} 300 {}] /A << /S /GoToR /F {} /NewWindow false{dest} >> >>", i * 22, i * 22 + 18, c.spec));
    }
    common::pdf(&objs)
}

fn resolution_kind(r: &Resolution) -> (&'static str, &'static str, String) {
    match r {
        Resolution::SameDirectory(p) => ("same", "", p.display().to_string()),
        Resolution::OutsideDirectory { reason, resolved } => (
            "outside",
            match reason {
                Outside::Absolute => "absolute",
                Outside::ParentEscape => "parent",
                Outside::Symlink => "symlink",
            },
            resolved.display().to_string(),
        ),
        Resolution::NotFound { expected_path, .. } => ("not_found", "", expected_path.display().to_string()),
        Resolution::Blocked { reason } => ("blocked", "", reason.code().to_string()),
        Resolution::Sandboxed { relative_hint, .. } => ("sandboxed", "", relative_hint.clone()),
    }
}

pub struct GoApp {
    dir: PathBuf,
    doc_dir: PathBuf,
    cases: Vec<Case>,
    targets: Vec<(FileSpec, Option<RemoteDest>)>,
    source: Document,
    bug: bool,
    reports: BTreeMap<String, GoToRReport>,
    case_info: Vec<GoToRCase>,
    boot_ok: bool,
    boot_detail: String,
}

impl GoApp {
    fn pipeline(&self, idx: usize, check_parent_bug: bool) -> GoToRReport {
        let c = &self.cases[idx];
        let (spec, dest) = &self.targets[idx];
        let mut report = GoToRReport { label: c.label.to_string(), ..Default::default() };
        let parsed = match gotor::parse(spec) {
            Ok(p) => {
                report.parse = "ok".into();
                Some(p)
            }
            Err(r) => {
                report.parse = r.code().into();
                None
            }
        };
        let res = if check_parent_bug && self.bug && parsed.as_ref().is_some_and(|p| p.parent_escapes > 0) {
            Resolution::SameDirectory(self.doc_dir.join("target.pdf"))
        } else {
            gotor::resolve(spec, Some(&self.doc_dir))
        };
        let (kind, out, _detail) = resolution_kind(&res);
        report.resolution = kind.into();
        report.outside = out.into();
        report.reason = match &res {
            Resolution::Blocked { reason } => reason.code().into(),
            Resolution::OutsideDirectory { reason, .. } => match reason {
                Outside::Absolute => "absolute".into(),
                Outside::ParentEscape => "parent".into(),
                Outside::Symlink => "symlink".into(),
            },
            _ => String::new(),
        };
        report.sandboxed = match gotor::resolve(spec, None) {
            Resolution::Sandboxed { .. } => "sandboxed".into(),
            Resolution::Blocked { reason } => format!("blocked:{}", reason.code()),
            other => resolution_kind(&other).0.into(),
        };
        if let Resolution::SameDirectory(path) = &res {
            match gotor::verify_pdf_file(path) {
                Ok(_) => {
                    report.verify = "ok".into();
                    if let Ok(doc) = Document::open(path) {
                        report.pages = Some(doc.page_count());
                        if let Some(d) = dest
                            && let Some((page, top)) = doc.resolve_remote_dest(d)
                        {
                            report.landed = Some(page);
                            report.top = top;
                        }
                    }
                }
                Err(r) => report.verify = r.code().into(),
            }
        }
        if let Some(RemoteDest::Named(name)) = dest
            && self.source.resolve_remote_dest(&RemoteDest::Named(name.clone())).is_some()
        {
            report.reason = "named-in-source".into();
        }
        report
    }
}

pub struct GoToRHost;

impl Host for GoToRHost {
    type App = GoApp;
    type Action = GoToRAction;
    type Reply = GoToRGot;
    type Snap = GoToRGot;

    fn open(&self, ctx: &HostCtx) -> Result<GoApp, Failure> {
        let dir = common::trial_dir(ctx, "gotor")?;
        let doc_dir = dir.join("doc_dir");
        let outside = dir.join("outside");
        std::fs::create_dir_all(doc_dir.join("sub")).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;
        std::fs::create_dir_all(&outside).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;

        let target = target_pdf();
        let nested = simple_pdf(3, |_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] >>".to_string());
        let secret = simple_pdf(2, |_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        std::fs::write(doc_dir.join("target.pdf"), &target).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;
        std::fs::write(doc_dir.join("sub/nested.pdf"), &nested).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;
        std::fs::write(outside.join("secret.pdf"), &secret).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;
        std::fs::write(doc_dir.join("fake.pdf"), b"MZ\x90\x00not a pdf").map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;
        // A symbolic link out of the document's folder; Windows without the privilege can't make
        // one, so its fixture leaves the case out (see cases()).
        #[cfg(unix)]
        std::os::unix::fs::symlink("../outside/secret.pdf", doc_dir.join("escape_link.pdf")).map_err(|e| Failure::assert("gotor/fixture", e.to_string()))?;

        let list = cases();
        let source = common::ok("gotor/source", Document::from_bytes(source_pdf(&list), None))?;
        let links = source.links(0);
        if links.len() != list.len() {
            return Err(Failure::assert("gotor/fixture", format!("{} links for {} cases", links.len(), list.len())));
        }
        let mut targets = Vec::new();
        for l in &links {
            match &l.target {
                LinkTarget::GoToR { file, dest, .. } => targets.push((file.clone(), dest.clone())),
                other => return Err(Failure::assert("gotor/fixture", format!("link is {other:?}"))),
            }
        }
        let case_info = list
            .iter()
            .map(|c| GoToRCase {
                label: c.label.into(),
                expect: match c.expect {
                    Expect::Blocked => "blocked".into(),
                    Expect::Outside(_) => "outside".into(),
                    Expect::NotFound => "not_found".into(),
                    Expect::NotPdf => "not_pdf".into(),
                    Expect::Same => "same".into(),
                },
                reason: match c.expect {
                    Expect::Outside(Outside::ParentEscape) => "parent".into(),
                    Expect::Outside(Outside::Absolute) => "absolute".into(),
                    Expect::Outside(Outside::Symlink) => "symlink".into(),
                    _ => String::new(),
                },
            })
            .collect();
        let mut app = GoApp { dir, doc_dir, cases: list, targets, source, bug: ctx.bug.as_deref() == Some(GOTOR_BUG), reports: BTreeMap::new(), case_info, boot_ok: true, boot_detail: String::new() };
        for i in 0..app.cases.len() {
            if app.cases[i].label == "parent" {
                continue;
            }
            let report = app.pipeline(i, false);
            if !report_ok(&app.case_info[i], &report) {
                app.boot_ok = false;
                if app.boot_detail.is_empty() {
                    app.boot_detail = format!("{} expected {} {} got {} {} reason {} verify {} parse {} sandbox {}", app.case_info[i].label, app.case_info[i].expect, app.case_info[i].reason, report.resolution, report.outside, report.reason, report.verify, report.parse, report.sandboxed);
                }
            }
            app.reports.insert(app.cases[i].label.to_string(), report);
        }
        Ok(app)
    }

    fn act(&self, app: &mut GoApp, action: GoToRAction, _ctx: &HostCtx) -> Result<GoToRGot, Failure> {
        match action {
            GoToRAction::Step { index } => {
                let i = index as usize % app.cases.len();
                let report = app.pipeline(i, true);
                app.reports.insert(app.cases[i].label.to_string(), report);
            }
            GoToRAction::StepParent => {
                let i = app.cases.iter().position(|c| c.label == "parent").unwrap_or(0);
                let report = app.pipeline(i, true);
                app.reports.insert(app.cases[i].label.to_string(), report);
            }
            GoToRAction::StepAll => {
                for i in 0..app.cases.len() {
                    let report = app.pipeline(i, true);
                    app.reports.insert(app.cases[i].label.to_string(), report);
                }
            }
        }
        Ok(go_snapshot(app))
    }

    fn observe(&self, app: &GoApp, _ctx: &HostCtx) -> Option<GoToRGot> {
        Some(go_snapshot(app))
    }

    fn close(&self, app: GoApp, _ctx: &HostCtx) {
        let dir = app.dir.clone();
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn report_ok(case: &GoToRCase, report: &GoToRReport) -> bool {
    match case.expect.as_str() {
        "blocked" => report.resolution == "blocked",
        "outside" => report.resolution == "outside" && report.outside == case.reason,
        "not_found" => report.resolution == "not_found",
        "not_pdf" => report.resolution == "same" && report.verify == "not_pdf",
        "same" => {
            if report.resolution != "same" || report.verify != "ok" {
                return false;
            }
            match case.label.as_str() {
                "target-explicit-4" => report.landed == Some(4) && report.top.is_some_and(|t| t.is_finite() && (0.0..=10_000.0).contains(&t)),
                "named-sec2" => report.landed == Some(4),
                "named-legacy" => report.landed == Some(1),
                _ => true,
            }
        }
        _ => false,
    }
}

fn go_snapshot(app: &GoApp) -> GoToRGot {
    let mut hostile_blocked = true;
    let mut escapes_outside = true;
    let mut fake_not_pdf = true;
    let mut remote_page = true;
    let mut remote_named = true;
    let mut sandboxed = true;
    for (i, c) in app.cases.iter().enumerate() {
        let info = &app.case_info[i];
        let Some(report) = app.reports.get(c.label) else { continue };
        if info.expect == "blocked" && report.resolution != "blocked" {
            hostile_blocked = false;
        }
        if info.expect == "outside" && (report.resolution != "outside" || report.outside != info.reason) {
            escapes_outside = false;
        }
        if info.expect == "not_pdf" && !(report.resolution == "same" && report.verify == "not_pdf") {
            fake_not_pdf = false;
        }
        if info.expect == "blocked" {
            if !report.sandboxed.starts_with("blocked") {
                sandboxed = false;
            }
        } else if report.sandboxed != "sandboxed" {
            sandboxed = false;
        }
        if !report_ok(info, report) {
            match info.expect.as_str() {
                "same" if info.label == "target-explicit-4" => remote_page = false,
                "same" if info.label.starts_with("named-") => remote_named = false,
                _ => {}
            }
        }
    }
    let nul_blocked = matches!(gotor::parse(&FileSpec::from_plain("a\0.pdf")), Err(reader_core::Refusal::Nul));
    GoToRGot { cases: app.case_info.clone(), reports: app.reports.values().cloned().collect(), inv: GoToRInv { hostile_blocked, nul_blocked, escapes_outside, fake_not_pdf, remote_page, remote_named, sandboxed }, boot_ok: app.boot_ok, boot_detail: app.boot_detail.clone() }
}

fn target_pdf() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 8 0 R >> /Dests << /LegacyDest [4 0 R /XYZ 0 600 0] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R] /Count 5 >>".to_string(),
    ];
    for i in 0..5 {
        let rot = if i == 4 { " /Rotate 90" } else { "" };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792]{rot} >>"));
    }
    objs.push("<< /Names [(sec2) [7 0 R /XYZ 0 700 0]] >>".to_string());
    common::pdf(&objs)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GoToRState;

pub struct GoToRTest;

impl Test for GoToRTest {
    type State = GoToRState;
    type Action = GoToRAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "gotor".into(),
            description: Some("Real /GoToR links through parse, resolve, verify and target open: relative, parent, absolute, symlink, hostile names, sandbox and remote pages/named dests".into()),
            max_steps: Some(30),
            bug: Some(GOTOR_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(GOTOR_HOST, GoToRHost)
    }

    fn state(&self) -> GoToRState {
        GoToRState
    }

    fn choices(&self, w: &World<'_, GoToRState>) -> Vec<Choice<GoToRAction>> {
        let got: GoToRGot = serde_json::from_value(w.snapshot(GOTOR_HOST).cloned().unwrap_or_default()).unwrap_or_default();
        let mut c = Vec::new();
        let n = got.cases.len().max(1) as u8;
        for i in 0..n {
            let label = got.cases.get(i as usize).map(|c| c.label.as_str()).unwrap_or("");
            let weight = match label {
                "parent" => 14,
                "target-explicit-4" | "named-sec2" | "named-legacy" => 6,
                "fake" | "absolute" | "symlink" => 4,
                "nested" => 4,
                "missing" => 2,
                _ => 1,
            };
            c.push(Choice::exact(GoToRAction::Step { index: i }).weight(weight));
        }
        c.push(Choice::exact(GoToRAction::StepParent).weight(16));
        c.push(Choice::exact(GoToRAction::StepAll).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, GoToRState>, action: GoToRAction) -> Result<(), Failure> {
        w.send(GOTOR_HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, GoToRState>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let got: GoToRGot = serde_json::from_value(reply).map_err(|e| Failure::assert("gotor/reply", e.to_string()))?;
        if !got.boot_ok {
            return Err(Failure::assert("gotor/fixture", "a boot fixture did not resolve as expected"));
        }
        for case in &got.cases {
            if let Some(report) = got.reports.iter().find(|r| r.label == case.label)
                && !report_ok(case, report)
            {
                return Err(Failure::assert("gotor/expectation", format!("{}: {} {} {} verify {}", case.label, report.resolution, report.outside, report.reason, report.verify)));
            }
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, GoToRState>) -> Result<(), Failure> {
        let Some(value) = w.snapshot(GOTOR_HOST) else { return Ok(()) };
        let got: GoToRGot = serde_json::from_value(value.clone()).map_err(|e| Failure::assert("gotor/snapshot", e.to_string()))?;
        for (name, ok) in [
            ("gotor/hostile-blocked", got.inv.hostile_blocked),
            ("gotor/nul-blocked", got.inv.nul_blocked),
            ("gotor/escapes-outside", got.inv.escapes_outside),
            ("gotor/fake-not-pdf", got.inv.fake_not_pdf),
            ("gotor/remote-page", got.inv.remote_page),
            ("gotor/remote-named", got.inv.remote_named),
            ("gotor/sandboxed", got.inv.sandboxed),
        ] {
            if !ok {
                return Err(Failure::assert(name, format!("a /GoToR case resolved unsafely or wrongly: {}", got.boot_detail)));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(PresentationTest), Box::new(NamedActionsTest), Box::new(GoToRTest)]
}