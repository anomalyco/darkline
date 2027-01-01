//! Tile-cache convergence invariant (issue #766): scrolling through many pages accumulates
//! off-screen previews in `PageRenderer`. Stopping on a page must converge cleanly to zero
//! renders/sec rather than evicting currently wanted tiles and re-requesting them forever,
//! including under tight budgets and in split view.
use super::{Desktop, Pdf, WINDOW, settle, snap};
use crate::common;
use reader_core::{Rect, TILE, TileKey, TileKind};
use reader_desktop::{app::App, tiles};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-tile-cache";
const BUG: &str = "tile-cache-eviction-loop";
const BUG_SHORT_SCROLL: &str = "short-scroll-tile-missed";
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
    ShortScrollCoverage,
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

fn settle_tiles(s: &mut App) -> Result<(), String> {
    tiles::sync(s);
    let mut converged = false;
    for _ in 0..32 {
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer never went idle while settling tiles".into());
        }
        if !s.landed.swap(false, Ordering::AcqRel) {
            converged = true;
            break;
        }
        tiles::sync(s);
    }
    if !converged {
        return Err("tiles failed to converge after 32 wakes".into());
    }
    Ok(())
}

fn drain_landed_tiles(s: &mut App) -> Result<(), String> {
    let mut converged = false;
    for _ in 0..32 {
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer never went idle while draining landed tiles".into());
        }
        if !s.landed.swap(false, Ordering::AcqRel) {
            converged = true;
            break;
        }
        tiles::sync(s);
    }
    if !converged {
        return Err("landed tiles failed to converge after 32 wakes".into());
    }
    Ok(())
}

fn check_visible_tiles(s: &App, what: &str) -> Result<(), String> {
    let tab = s.tab().ok_or("missing tab")?;
    let doc = tab.doc.as_ref().ok_or("missing doc")?;
    let v = &tab.view;
    let view = Rect::from_xywh(v.scroll[0], v.scroll[1], s.viewport[0], s.viewport[1]);
    let plan = tiles::plan_themed(doc, &v.layout, v.scroll, s.viewport, s.scale, v.page_theme, &|_| false);
    for k in plan.tiles.iter().filter(|k| tiles::meets(k, v.layout.page_rect(k.page as usize), &view, s.scale)) {
        let sh = s.tiles.get(k).ok_or_else(|| format!("{what}: visible tile {k:?} missing"))?;
        if sh.provisional {
            return Err(format!("{what}: visible tile {k:?} stayed provisional"));
        }
    }
    Ok(())
}

struct Blit<'a> {
    bw: usize,
    bh: usize,
    ox: i32,
    oy: i32,
    w: usize,
    h: usize,
    src: Option<&'a [u8]>,
    fill: [u8; 4],
}

fn blit_rect(dst: &mut [u8], b: Blit<'_>) -> Result<(), String> {
    let Blit { bw, bh, ox, oy, w, h, src, fill } = b;
    if w == 0 || h == 0 {
        return Ok(());
    }
    if let Some(src) = src && src.len() != w * h * 4 {
        return Err(format!("tile pixels {} bytes != {w}x{h} RGBA", src.len()));
    }
    let x0 = ox.max(0) as usize;
    let x1 = (ox + w as i32).min(bw as i32);
    if x1 <= x0 as i32 {
        return Ok(());
    }
    let y0 = oy.max(0) as usize;
    let y1 = (oy + h as i32).min(bh as i32);
    if y1 <= y0 as i32 {
        return Ok(());
    }
    let sx = x0 as i32 - ox;
    let count = (x1 - x0 as i32) as usize;
    for y in y0..y1 as usize {
        let sy = y as i32 - oy;
        let d = (y * bw + x0) * 4;
        if let Some(src) = src {
            let s0 = (sy as usize * w + sx as usize) * 4;
            dst[d..d + count * 4].copy_from_slice(&src[s0..s0 + count * 4]);
        } else {
            for x in 0..count {
                dst[d + x * 4..d + x * 4 + 4].copy_from_slice(&fill);
            }
        }
    }
    Ok(())
}

/// The viewport's visible pixels assembled from the sharp tiles the view shows, in device pixels.
fn composite_viewport(s: &App) -> Result<Vec<u8>, String> {
    let tab = s.tab().ok_or("missing tab")?;
    let doc = tab.doc.as_ref().ok_or("missing doc")?;
    let v = &tab.view;
    let bw = (s.viewport[0] * s.scale).round().max(0.0) as usize;
    let bh = (s.viewport[1] * s.scale).round().max(0.0) as usize;
    if bw == 0 || bh == 0 {
        return Err(format!("invalid viewport pixels {bw}x{bh}"));
    }
    let mut buf = vec![255u8; bw * bh * 4];
    let view = Rect::from_xywh(v.scroll[0], v.scroll[1], s.viewport[0], s.viewport[1]);
    let q = TileKey::quantize(v.layout.zoom * s.scale);
    let id = doc.id();
    let generation = doc.layer_generation();
    let theme = v.page_theme;
    for (k, sh) in &s.tiles {
        if k.doc != id || k.theme != theme || k.layers != generation || k.scale_q != q {
            continue;
        }
        let TileKind::Tile { .. } = k.kind else { continue };
        if sh.provisional {
            continue;
        }
        let r = v.layout.page_rect(k.page as usize);
        if !tiles::meets(k, r, &view, s.scale) {
            continue;
        }
        let ox = ((r.x0 - v.scroll[0]) * s.scale + sh.x as f32).round() as i32;
        let oy = ((r.y0 - v.scroll[1]) * s.scale + sh.y as f32).round() as i32;
        if let Some(px) = &sh.px {
            let mut err = None;
            let shown = px.with_rgba(|w, h, bytes| {
                if w != sh.w || h != sh.h {
                    err = Some(format!("tile {k:?} pixels {w}x{h} differ from shown {}x{}", sh.w, sh.h));
                    return;
                }
                if let Err(e) = blit_rect(&mut buf, Blit { bw, bh, ox, oy, w: w as usize, h: h as usize, src: Some(bytes), fill: [0; 4] }) {
                    err = Some(e);
                }
            });
            if shown.is_none() {
                return Err(format!("tile {k:?} has no readable RGBA pixels"));
            }
            if let Some(e) = err {
                return Err(e);
            }
        } else {
            let enc = |c: f32| (reader_desktop::rune::color::srgb_encode(c.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u8;
            let fill = [
                enc(sh.solid.r),
                enc(sh.solid.g),
                enc(sh.solid.b),
                (sh.solid.a.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8,
            ];
            blit_rect(&mut buf, Blit { bw, bh, ox, oy, w: sh.w as usize, h: sh.h as usize, src: None, fill })?;
        }
    }
    Ok(buf)
}

/// A scroll start just before a tile edge at `edge`, and the scroll after a short pan that crosses
/// the edge while the half-tile scroll cell stays the same.
fn short_scroll_axis(edge: f32, view_len: f32, max_start: f32, half: f32, pan: f32, scale: f32) -> Result<(f32, f32), String> {
    if scale <= 0.0 || !scale.is_finite() || half <= 0.0 || !half.is_finite() || pan <= 0.0 || !pan.is_finite() {
        return Err(format!("invalid short pan geometry scale {scale} half {half} pan {pan}"));
    }
    let snap = |v: f32| (v * scale).round() / scale;
    let base = edge - view_len;
    let pan_px = (pan * scale).round().max(2.0) as i32;
    let want_px = (pan * (2.0 / 3.0) * scale).round().clamp(1.0, pan_px as f32) as i32;
    let mut order = Vec::with_capacity(pan_px as usize);
    order.push(want_px);
    for d in 1..pan_px {
        if want_px - d >= 1 {
            order.push(want_px - d);
        }
        if want_px + d < pan_px {
            order.push(want_px + d);
        }
    }
    for g in order {
        let start = snap(base - g as f32 / scale);
        let after = snap(start + pan);
        let gap = edge - (start + view_len);
        if start < 0.0 || after < 0.0 || after > max_start + 0.001 {
            continue;
        }
        if gap <= 0.0 || gap >= half || after + view_len <= edge {
            continue;
        }
        if (after - start) <= 0.0 || (after - start) >= half {
            continue;
        }
        if (start / half).floor() != (after / half).floor() {
            continue;
        }
        return Ok((start, after));
    }
    Err(format!("no short pan across edge {edge} for view {view_len} half {half}"))
}

fn short_scroll_in(s: &mut App, scale: f32, planted: bool) -> Result<(), String> {
    s.gpu = None;
    let viewport = s.viewport;
    if viewport[0] <= 0.0 || viewport[1] <= 0.0 || !viewport[0].is_finite() || !viewport[1].is_finite() {
        return Err(format!("invalid viewport {viewport:?}"));
    }
    let (doc_id, generation, theme, r, layout_zoom) = {
        let tab = s.tab().ok_or("missing tab")?;
        let doc = tab.doc.as_ref().ok_or("missing doc")?;
        if tab.view.layout.len() < 2 {
            return Err(format!("layout has only {} pages", tab.view.layout.len()));
        }
        (doc.id(), doc.layer_generation(), tab.view.page_theme, tab.view.layout.page_rect(1), tab.view.layout.zoom)
    };
    let tile = TILE as f32 / scale.max(0.1);
    let half = tile * 0.5;
    let pan = (half * 0.5).min(12.0);
    if pan <= 0.0 {
        return Err(format!("invalid short pan for scale {scale}"));
    }
    // Page 1 spans multiple tiles on both axes at 2x zoom: its column 2 left edge past the
    // right viewport edge and its row 1 top edge past the bottom edge.
    let edge_x = r.x0 + 2.0 * tile;
    let edge_y = r.y0 + tile;
    let (max_x, max_y) = {
        let tab = s.tab().ok_or("missing tab")?;
        ((tab.view.layout.width - viewport[0]).max(0.0), (tab.view.layout.height - viewport[1]).max(0.0))
    };
    let (start_x, after_x) = short_scroll_axis(edge_x, viewport[0], max_x, half, pan, scale)?;
    let (start_y, after_y) = short_scroll_axis(edge_y, viewport[1], max_y, half, pan, scale)?;
    let start = [start_x, start_y];
    let after = [after_x, after_y];
    {
        let tab = s.tab_mut().ok_or("missing tab")?;
        tab.view.scroll = start;
        tab.view.apply_scroll(viewport, scale);
        if (tab.view.scroll[0] - start[0]).abs() > 0.01 || (tab.view.scroll[1] - start[1]).abs() > 0.01 {
            return Err(format!("short-scroll start snapped from {start:?} to {:?}", tab.view.scroll));
        }
    }
    let view_before = Rect::from_xywh(start[0], start[1], viewport[0], viewport[1]);
    let view_after = Rect::from_xywh(after[0], after[1], viewport[0], viewport[1]);
    let rs = layout_zoom * scale;
    let target_x = TileKey::tile(doc_id, 1, rs, 2, 0).with_layers(generation).with_theme(theme);
    let target_y = TileKey::tile(doc_id, 1, rs, 0, 1).with_layers(generation).with_theme(theme);
    if tiles::meets(&target_x, r, &view_before, scale) || !tiles::meets(&target_x, r, &view_after, scale) {
        return Err(format!("target tile {target_x:?} not newly exposed by horizontal pan"));
    }
    if tiles::meets(&target_y, r, &view_before, scale) || !tiles::meets(&target_y, r, &view_after, scale) {
        return Err(format!("target tile {target_y:?} not newly exposed by vertical pan"));
    }
    tiles::let_go(s);
    settle_tiles(s)?;
    if s.tiles.contains_key(&target_x) || s.tiles.contains_key(&target_y) {
        return Err(format!("newly exposed tiles were already shown before the short pan: {target_x:?}, {target_y:?}"));
    }
    if planted {
        let tab = s.tab_mut().ok_or("missing tab")?;
        tab.view.scroll = after;
        tab.view.apply_scroll(viewport, scale);
    } else {
        let moved_x = s.pan(after_x - start_x, 0.0);
        let moved_y = s.pan(0.0, after_y - start_y);
        if !moved_x || !moved_y {
            return Err(format!("short pan did not request a tile sync (x={moved_x}, y={moved_y})"));
        }
        drain_landed_tiles(s)?;
    }
    let now = s.tab().ok_or("missing tab")?.view.scroll;
    if (now[0] - after[0]).abs() > 0.01 || (now[1] - after[1]).abs() > 0.01 {
        return Err(format!("short pan landed at {now:?}, expected {after:?}"));
    }
    let what = format!("short scroll scale {scale}");
    check_visible_tiles(s, &what)?;
    let got = composite_viewport(s)?;
    tiles::let_go(s);
    settle_tiles(s)?;
    let ref_scroll = s.tab().ok_or("missing tab")?.view.scroll;
    if (ref_scroll[0] - after[0]).abs() > 0.01 || (ref_scroll[1] - after[1]).abs() > 0.01 {
        return Err(format!("reference scroll drifted from {after:?} to {ref_scroll:?}"));
    }
    check_visible_tiles(s, &format!("direct-jump reference scale {scale}"))?;
    let want = composite_viewport(s)?;
    if got != want {
        let diffs = got.iter().zip(&want).filter(|(a, b)| a != b).count();
        let first = got.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(0);
        return Err(format!("{what}: {diffs} viewport bytes differ from direct-jump reference (first at byte {first}: {} != {})", got[first], want[first]));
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
        let short_scroll = ctx.bug.as_deref() == Some(BUG_SHORT_SCROLL);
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
                Action::ShortScrollCoverage => {
                    let gpu = rt.state.gpu.take();
                    let prev_budget = rt.state.renderer.stats().budget;
                    let prev_view = rt.state.tab().map(|t| (t.view.fit, t.view.layout.zoom, t.view.scroll));
                    let was_split = reader_desktop::split::two(&rt.state);
                    if was_split {
                        reader_desktop::split::toggle(&mut rt.state);
                        settle(rt);
                    }
                    rt.state.renderer.set_budget(64 << 20);
                    let mut out: Result<(), String> = Ok(());
                    for scale in [1.25_f32, 1.5_f32] {
                        rt.set_viewport((480.0_f32, 480.0_f32), scale);
                        rt.update(move |s, _| {
                            s.scale = scale;
                            s.gpu = None;
                            s.relayout();
                        });
                        settle(rt);
                        rt.update(|s, _| {
                            s.gpu = None;
                            s.set_zoom(2.0, None);
                        });
                        settle(rt);
                        if let Err(e) = short_scroll_in(&mut rt.state, scale, short_scroll) {
                            out = Err(e);
                            break;
                        }
                    }
                    rt.set_viewport(WINDOW, 1.0);
                    rt.update(move |s, _| {
                        s.scale = 1.0;
                        s.gpu = gpu;
                        s.renderer.set_budget(prev_budget);
                    });
                    settle(rt);
                    rt.update(move |s, _| {
                        if let Some((fit, zoom, scroll)) = prev_view
                            && let Some(tab) = s.tab_mut()
                        {
                            tab.view.fit = fit;
                            tab.view.layout.zoom = zoom;
                            tab.view.scroll = scroll;
                        }
                        s.relayout();
                    });
                    settle(rt);
                    if was_split {
                        reader_desktop::split::toggle(&mut rt.state);
                        reader_desktop::split::pick_this(&mut rt.state);
                    }
                    settle(rt);
                    out?;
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
        vec![
            Choice::exact(ScrollStep),
            Choice::exact(JumpEnd),
            Choice::exact(JumpTop),
            Choice::exact(StalePreviewBudget),
            Choice::exact(TightBudget),
            Choice::exact(ToggleSplit),
            Choice::exact(ShortScrollCoverage).weight(2),
        ]
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}
