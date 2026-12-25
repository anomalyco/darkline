//! Tile-cache convergence invariant (issue #766): scrolling through many pages accumulates
//! off-screen previews in `PageRenderer`. Stopping on a page must converge cleanly to zero
//! renders/sec rather than evicting currently wanted tiles and re-requesting them forever,
//! including under tight budgets and in split view.
use super::{Desktop, Pdf, WINDOW, settle, snap};
use crate::common;
use reader_core::Rect;
use reader_desktop::{app::App, tiles};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-tile-cache";
const BUG: &str = "tile-cache-eviction-loop";
const DOC_NAME: &str = "striped.pdf";
const PAGE_COUNT: usize = 24;
/// Tight enough that accumulated off-screen previews fill the budget (~12 pages of previews at
/// ~640x160x4 = ~400 KiB each), while wanted tiles + previews for the active view still fit.
const STALE_PREVIEW_BUDGET: usize = 6 << 20;
/// Smaller than a full view + half-screen read-ahead set so tight-budget overflow/deferral runs.
const TIGHT_BUDGET: usize = 3 << 20;

pub(super) struct TileCacheConvergence;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    ScrollStep,
    JumpEnd,
    JumpTop,
    StalePreviewBudget,
    TightBudget,
    ToggleSplit,
}

/// Striped 1000x250 pt pages so no tile or preview collapses to a solid colour (mirrors #766's
/// tile-loop.pdf without needing 360 pages).
fn striped_pdf() -> Vec<u8> {
    let (w, h) = (1000, 250);
    let mut stripes = String::new();
    let mut i = -h;
    while i < w {
        stripes.push_str(&format!("{i} 0 m {} {h} l {} {h} l {} 0 l f\n", i + h, i + h + 8, i + 8));
        i += 20;
    }
    let body = format!("0.2 0.4 0.7 rg\n{stripes}");
    let mut pdf = Pdf::new();
    pdf.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    let kids: Vec<String> = (0..PAGE_COUNT).map(|p| format!("{} 0 R", 4 + p)).collect();
    pdf.str(2, format!("<< /Type /Pages /Count {PAGE_COUNT} /Kids [{}] >>", kids.join(" ")));
    pdf.str(3, format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
    for p in 0..PAGE_COUNT {
        pdf.str(4 + p, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 3 0 R >>"));
    }
    pdf.finish()
}

fn check_converges(s: &mut App, planted: bool) -> Result<(), String> {
    // Interactive mode: tiles::sync does not block internally, so the real landed -> sync wake
    // loop runs just as it does in a live window.
    s.settle = true;
    let start_rendered = s.renderer.stats().rendered;
    if planted && let Some(doc_id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) {
        // Seed the first miss without touching s.landed so the real renderer -> notify cycle
        // drives every wake below.
        let n = s.tab().map_or(0, |t| t.view.layout.len());
        s.renderer.forget_tiles(doc_id, 0..n);
    }
    tiles::sync(s);
    let mut wakes = 0usize;
    loop {
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer never went idle".into());
        }
        if !s.landed.swap(false, Ordering::AcqRel) {
            break;
        }
        wakes += 1;
        if wakes > 16 {
            let rendered = s.renderer.stats().rendered;
            return Err(format!("tile cache failed to converge after {wakes} wakes (rendered {start_rendered} -> {rendered})"));
        }
        if planted && let Some(doc_id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) {
            // Planted fault: drop cached off-screen tiles without setting s.landed; the real
            // tiles::sync -> PageRenderer -> notify loop keeps waking and re-rendering.
            let n = s.tab().map_or(0, |t| t.view.layout.len());
            s.renderer.forget_tiles(doc_id, 0..n);
        }
        tiles::sync(s);
    }
    let before = s.renderer.stats();
    if before.queued != 0 || before.in_flight != 0 {
        return Err(format!("renderer still busy after settling: {before:?}"));
    }
    if before.bytes > before.budget && before.entries > 1 {
        return Err(format!("tile cache exceeded budget: {} > {}", before.bytes, before.budget));
    }
    // Repeating sync once settled must produce 0 additional renders.
    for _ in 0..3 {
        tiles::sync(s);
        if !s.renderer.wait_idle(Duration::from_secs(5)) {
            return Err("renderer did not stay idle on repeat sync".into());
        }
    }
    let after = s.renderer.stats();
    if after.rendered != before.rendered {
        return Err(format!("tile cache kept rendering after settling: {} -> {}", before.rendered, after.rendered));
    }
    // Every visible CPU sharp tile on the active tab (and second split pane when open) must have
    // landed exact in s.tiles.
    let tab = s.tab().ok_or("missing tab")?;
    let doc = tab.doc.as_ref().ok_or("missing doc")?;
    let v = &tab.view;
    let view = Rect::from_xywh(v.scroll[0], v.scroll[1], s.viewport[0], s.viewport[1]);
    let plan = tiles::plan_themed(doc, &v.layout, v.scroll, s.viewport, s.scale, v.page_theme, &|_| false);
    for k in plan.tiles.iter().filter(|k| tiles::meets(k, v.layout.page_rect(k.page as usize), &view, s.scale)) {
        let sh = s.tiles.get(k).ok_or_else(|| format!("visible tile {k:?} missing after convergence"))?;
        if sh.provisional {
            return Err(format!("visible tile {k:?} stayed provisional after convergence"));
        }
    }
    if reader_desktop::split::two(s)
        && let Some((other_tab, ov)) = reader_desktop::split::other_view(s)
        && let Some(other_doc) = other_tab.doc.as_ref()
    {
        let oview = Rect::from_xywh(ov.scroll[0], ov.scroll[1], ov.viewport[0], ov.viewport[1]);
        let oplan = tiles::plan_themed(other_doc, &ov.layout, ov.scroll, ov.viewport, s.scale, ov.page_theme, &|_| false);
        for k in oplan.tiles.iter().filter(|k| tiles::meets(k, ov.layout.page_rect(k.page as usize), &oview, s.scale)) {
            let sh = s.tiles.get(k).ok_or_else(|| format!("other pane visible tile {k:?} missing after convergence"))?;
            if sh.provisional {
                return Err(format!("other pane visible tile {k:?} stayed provisional after convergence"));
            }
        }
    }
    Ok(())
}

impl Host for TileCacheConvergence {
    type App = Desktop;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        std::fs::write(dir.join(DOC_NAME), striped_pdf()).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let app = Desktop::start(dir.clone())?;
        app.run(move |rt| {
            rt.set_viewport(WINDOW, 1.0);
            rt.state.open_path(dir.join(DOC_NAME));
            settle(rt);
            // Leave rt.state.render_budget at RENDER_BUDGET so tiles::sync keeps our tight
            // renderer budget rather than resetting it back to 256 MiB.
            rt.state.renderer.set_budget(STALE_PREVIEW_BUDGET);
            // Scroll through pages so stale off-screen previews fill the cache before actions run.
            for _ in 0..8 {
                rt.state.scroll_by(0.0, 700.0);
                tiles::sync(&mut rt.state);
                let _ = rt.state.renderer.wait_idle(Duration::from_secs(10));
            }
            check_converges(&mut rt.state, false)?;
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        app.run(move |rt| {
            match action {
                Action::ScrollStep => {
                    rt.state.scroll_by(0.0, 500.0);
                }
                Action::JumpEnd => {
                    rt.state.scroll_by(0.0, 50_000.0);
                }
                Action::JumpTop => {
                    rt.state.scroll_by(0.0, -50_000.0);
                }
                Action::StalePreviewBudget => rt.state.renderer.set_budget(STALE_PREVIEW_BUDGET),
                Action::TightBudget => rt.state.renderer.set_budget(TIGHT_BUDGET),
                Action::ToggleSplit => {
                    if reader_desktop::split::two(&rt.state) {
                        reader_desktop::split::toggle(&mut rt.state);
                    } else {
                        reader_desktop::split::toggle(&mut rt.state);
                        reader_desktop::split::pick_this(&mut rt.state);
                    }
                    settle(rt);
                }
            }
            check_converges(&mut rt.state, planted)?;
            Ok(snap(rt))
        })
        .map(drop)
        .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for TileCacheConvergence {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(6), bug: Some(BUG.into()), ..Default::default() }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, TileCacheConvergence)
    }
    fn state(&self) -> usize {
        0
    }
    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        [ScrollStep, JumpEnd, JumpTop, StalePreviewBudget, TightBudget, ToggleSplit].into_iter().map(Choice::exact).collect()
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}
