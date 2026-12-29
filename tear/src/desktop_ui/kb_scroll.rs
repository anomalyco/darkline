//! Keyboard scrolling through the real desktop app on Rune's headless Runtime, on its frame
//! clock: a held arrow ramps smoothly without a repeat sawtooth or a jump, a tap lands exactly on
//! its target, Page Up and Down and Space glide a screen and land exactly there, and motion stops
//! at the ends, on release, on blur, on a press, a zoom, a wheel, Find, a tab switch, smooth
//! scroll off, or Reduce Motion. Under smooth scroll off or Reduce Motion every step lands at
//! once. A synced split's other pane follows every frame.
//!
//! --plant-bug (`kb-scroll-stuck-on-blur`) skips the window's blur stop so a held scroll carries
//! on into the blurred window; --bug-name `kb-scroll-repeat-sawtooth` sends an arrow key's OS
//! repeat as the old wheel notch (a 25 percent jump and a velocity reset).

use super::{Desktop, FRAME, MULTI, finish_tiles, name, primary_mod, settle, snap, write_fixtures};
use crate::common;
use reader_desktop::app::{self, App};
use reader_desktop::commands;
use reader_desktop::layout::GAP;
use reader_desktop::rune::{Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, WheelEvent};
use reader_desktop::split;
use reader_desktop::tab::Fit;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-kb-scroll";
const BUG_STUCK_ON_BLUR: &str = "kb-scroll-stuck-on-blur";
const BUG_REPEAT_SAWTOOTH: &str = "kb-scroll-repeat-sawtooth";
const FRAME_120: f64 = 1.0 / 120.0;
const LINE: f32 = 48.0;
const CRUISE_VEL: f32 = 820.0;

type Rt = Runtime<App>;

pub(super) struct KbScroll;

pub(super) struct Kb {
    app: Desktop,
    track: Arc<Mutex<Track>>,
    dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    /// Press the arrow key: Down when `down`, Up otherwise.
    ArrowDown { down: bool },
    /// Release the arrow key: Down when `down`, Up otherwise.
    ArrowUp { down: bool },
    /// Press one frame and release: Down when `down`, Up otherwise.
    ArrowTap { down: bool },
    /// An OS key repeat of the held arrow key.
    ArrowRepeat,
    /// Page Up or Down, or Space or Shift+Space.
    Page { down: bool, space: bool },
    /// Step frames at 60 Hz or 120 Hz.
    Frames { n: u8, hz120: bool },
    /// The window loses focus.
    Blur,
    /// The window regains focus.
    Focus,
    /// A press beside the pages.
    Press,
    /// Zoom in or out.
    Zoom { up: bool },
    /// A precision trackpad scroll over the pages.
    Wheel { down: bool },
    /// Find opens, then closes and blurs its field.
    FindInterrupt,
    /// Switch tabs, then back.
    SwitchTab,
    /// Set up a synced split, or toggle its sync.
    ToggleSplitSync,
    /// Smooth scrolling on or off.
    Smooth { on: bool },
    /// System Reduce Motion on or off.
    Reduce { on: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Idle,
    Held { dir: i8 },
    Glide { goal: f32 },
}

struct Track {
    focused: bool,
    smooth: bool,
    reduced: bool,
    /// The physical arrow key still down: `Some(true)` Down, `Some(false)` Up.
    held: Option<bool>,
    mode: Mode,
    releasing: bool,
    held_for: f64,
    last_repeat: Option<f64>,
    repeat_gap: Option<f64>,
    /// The last held frame's displayed delta and dt, for the repeat sawtooth check.
    prev: Option<(f32, f64)>,
    glide_frames: f64,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            focused: true,
            smooth: true,
            reduced: false,
            held: None,
            mode: Mode::Idle,
            releasing: false,
            held_for: 0.0,
            last_repeat: None,
            repeat_gap: None,
            prev: None,
            glide_frames: 0.0,
        }
    }
}

fn y(rt: &Rt) -> f32 {
    rt.state.tab().map_or(0.0, |t| t.view.scroll[1])
}

fn scroll(rt: &Rt) -> [f32; 2] {
    rt.state.tab().map_or([0.0; 2], |t| t.view.scroll)
}

fn scaling(rt: &Rt) -> f32 {
    if rt.state.scale.is_finite() { rt.state.scale.max(0.1) } else { 1.0 }
}

fn landing_tol(rt: &Rt) -> f32 {
    0.5 / scaling(rt) + 0.05
}

fn limits(rt: &Rt) -> [f32; 2] {
    let vp = rt.state.viewport;
    rt.state.tab().map_or([0.0; 2], |t| [(t.view.layout.width - vp[0]).max(0.0), (t.view.layout.height - vp[1]).max(0.0)])
}

fn key_scrolling(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.view.key_scrolling())
}

fn key_held(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.view.key_scroll_held())
}

fn motion(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.view.notching() || t.view.coasting())
}

fn check_bounds(rt: &Rt, ctx: &str) -> Result<(), String> {
    let tol = landing_tol(rt);
    let s = scroll(rt);
    let lim = limits(rt);
    if !s[0].is_finite() || !s[1].is_finite() {
        return Err(format!("{ctx}: scroll is not finite: {s:?}"));
    }
    if s[0] < -tol || s[0] > lim[0] + tol || s[1] < -tol || s[1] > lim[1] + tol {
        return Err(format!("{ctx}: scroll {s:?} is outside [0, {lim:?}]"));
    }
    Ok(())
}

/// The middle of the focused pane's pages.
fn middle(rt: &Rt) -> Result<(f32, f32), String> {
    let key = match &rt.state.split {
        Some(sp) if split::two(&rt.state) => format!("pane-body-{}", sp.focus),
        _ => "canvas".to_string(),
    };
    let r = rt.presented(&key).ok_or(format!("no {key}"))?.0;
    Ok((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5))
}

/// How far a synced split's other pane is from where the focused one's place puts it, and where
/// that is.
fn off_sync(rt: &Rt) -> Option<(f32, f32)> {
    let s = &rt.state;
    let sp = s.split.as_ref().filter(|_| split::two(s))?;
    let (lock, tab, (_, other)) = (sp.sync?, s.tab()?, split::other_view(s)?);
    let lead = split::pos(&tab.view.layout, tab.view.scroll, s.viewport)?;
    let want = split::scroll_for(&other.layout, split::follow(lead, lock, sp.focus), other.viewport);
    Some(((want[1] - other.scroll[1]).abs(), want[1]))
}

/// A keyboard scroll frame keeps a synced pane that followed following.
fn followed(rt: &Rt, was: Option<(f32, f32)>) -> Result<(), String> {
    if let (Some((before, _)), Some((now, want))) = (was, off_sync(rt))
        && before <= 1.0
        && now > 1.0
    {
        let at = split::other_view(&rt.state).map_or(0.0, |(_, v)| v.scroll[1]);
        return Err(format!("the synced pane stayed at {at} while the focused one's place puts it at {want}"));
    }
    Ok(())
}

/// A screen step's target scroll offset for the current view and direction.
fn page_target(rt: &Rt, down: bool) -> f32 {
    let vp = rt.state.viewport;
    let h = (vp[1] - 40.0).max(0.0);
    let before = y(rt);
    let limit = limits(rt)[1];
    let base = before.clamp(0.0, limit);
    let delta = fitted_page_delta(rt, down).unwrap_or(if down { h } else { -h });
    (base + delta).clamp(0.0, limit)
}

/// In Fit Page, the next or previous row top, keeping the overlap when a taller page would skip
/// content; the same target the screen command asks for.
fn fitted_page_delta(rt: &Rt, down: bool) -> Option<f32> {
    let view = &rt.state.tab()?.view;
    if view.fit != Fit::Page || view.layout.arrange.grid() || rt.state.overlay.active {
        return None;
    }
    let vp = rt.state.viewport;
    if !vp[1].is_finite() || vp[1] <= 0.0 {
        return None;
    }
    let scale = scaling(rt);
    let maxy = (view.layout.height - vp[1]).max(0.0);
    let base_y = view.scroll[1];
    let mut row = view.layout.row_of(view.current_page_at(base_y, vp));
    loop {
        let target = if down { row.end } else { row.start.checked_sub(1)? };
        let dy = view.layout.row_tops.get(target)? - GAP - base_y;
        let signed = if down { dy } else { -dy };
        if !signed.is_finite() || signed > vp[1] {
            return None;
        }
        if signed > 0.0 {
            let snapped = ((base_y + dy).clamp(0.0, maxy) * scale).round() / scale;
            if if down { snapped > view.scroll[1] } else { snapped < view.scroll[1] } {
                return Some(dy);
            }
        }
        row = view.layout.row_of(target);
    }
}

fn frame_weight(dt: f64) -> f64 {
    if dt < 0.012 { 0.5 } else { 1.0 }
}

fn ensure_focus(rt: &mut Rt, t: &mut Track) -> Result<(), String> {
    if t.focused && rt.state.window_focused {
        return Ok(());
    }
    let before = scroll(rt);
    rt.window_focus(true);
    rt.frame(FRAME);
    if !rt.state.window_focused {
        rt.frame(FRAME);
    }
    if !rt.state.window_focused {
        return Err("the window did not regain focus".into());
    }
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err("a keyboard scroll started while the window regained focus".into());
    }
    let after = scroll(rt);
    if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
        return Err(format!("the view moved while the window regained focus from {before:?} to {after:?}"));
    }
    t.focused = true;
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    Ok(())
}

/// One plain frame, checked against the motion the tracker expects.
fn advance(rt: &mut Rt, t: &mut Track, dt: f64, ctx: &str) -> Result<(), String> {
    let before = scroll(rt);
    let synced = off_sync(rt);
    match t.mode {
        Mode::Idle => {
            if key_scrolling(rt) || key_held(rt) || motion(rt) {
                return Err(format!("{ctx}: unexpected scroll motion active while idle"));
            }
            rt.frame(dt);
            followed(rt, synced)?;
            check_bounds(rt, ctx)?;
            let after = scroll(rt);
            if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
                return Err(format!("{ctx}: the view moved by itself from {before:?} to {after:?}"));
            }
            if key_scrolling(rt) || key_held(rt) || motion(rt) {
                return Err(format!("{ctx}: scroll motion started while idle"));
            }
            Ok(())
        }
        Mode::Held { dir } => {
            if !key_scrolling(rt) || !key_held(rt) {
                return Err(format!("{ctx}: expected a held keyboard scroll before the frame"));
            }
            if motion(rt) {
                return Err(format!("{ctx}: wheel motion active during a held keyboard scroll"));
            }
            rt.frame(dt);
            followed(rt, synced)?;
            check_bounds(rt, ctx)?;
            let after = scroll(rt);
            let delta = (after[1] - before[1]) * f32::from(dir);
            if (after[0] - before[0]).abs() > 0.01 {
                return Err(format!("{ctx}: held vertical scroll moved x from {:.3} to {:.3}", before[0], after[0]));
            }
            let held = key_held(rt);
            let scrolling = key_scrolling(rt);
            if motion(rt) {
                return Err(format!("{ctx}: wheel motion started during a held keyboard scroll"));
            }
            if scrolling && held {
                if t.releasing {
                    return Err(format!("{ctx}: the released key still holds its scroll"));
                }
                if delta < -0.01 {
                    return Err(format!("{ctx}: held scroll reversed from {:.3} to {:.3} (dir {dir})", before[1], after[1]));
                }
                let max_step = CRUISE_VEL * dt as f32 + 2.0;
                if delta > max_step {
                    return Err(format!("{ctx}: held scroll jumped {delta:.3} pt in one {:.1} ms frame (max {max_step:.3})", dt * 1000.0));
                }
                if let Some((pd, pdt)) = t.prev
                    && (dt - pdt).abs() < 1e-9
                {
                    let max_accel = 6400.0 * (dt * dt) as f32 + 2.5;
                    if delta - pd > max_accel {
                        return Err(format!("{ctx}: held scroll sawtooth: delta {delta:.3} after {pd:.3} (max {max_accel:.3})"));
                    }
                }
                t.prev = Some((delta, dt));
                t.held_for += dt;
                return Ok(());
            }
            if scrolling && !held {
                let to = rt.state.tab().and_then(|tab| tab.view.key_scroll_to()).map(|to| to[1])
                    .ok_or_else(|| format!("{ctx}: keyboard scroll has no target"))?;
                let s = (to - before[1]).signum();
                if s != 0.0 {
                    let step = (after[1] - before[1]) * s;
                    if step < -0.01 {
                        return Err(format!("{ctx}: glide reversed from {:.3} to {:.3} toward {to:.3}", before[1], after[1]));
                    }
                    let tol = landing_tol(rt);
                    if (s > 0.0 && after[1] > to + tol) || (s < 0.0 && after[1] < to - tol) {
                        return Err(format!("{ctx}: glide overshot {to:.3}: {:.3}", after[1]));
                    }
                }
                t.mode = Mode::Glide { goal: to };
                t.prev = None;
                t.glide_frames = frame_weight(dt);
                t.releasing = false;
                return Ok(());
            }
            if !scrolling && !held {
                if delta < -0.01 && !t.releasing {
                    return Err(format!("{ctx}: held scroll reversed at the end from {:.3} to {:.3} (dir {dir})", before[1], after[1]));
                }
                if t.releasing {
                    t.mode = Mode::Idle;
                    t.prev = None;
                    t.releasing = false;
                    return Ok(());
                }
                let lim = limits(rt);
                let tol = landing_tol(rt);
                let at_edge = if dir > 0 { after[1] >= lim[1] - tol } else { after[1] <= tol };
                let expired = if let Some(lr) = t.last_repeat {
                    let timeout = t.repeat_gap.map_or(0.6, |g| (g * 3.5).max(0.6));
                    rt.clock() - lr > timeout
                } else {
                    t.held_for + dt > 10.0
                };
                if !at_edge && !expired {
                    return Err(format!("{ctx}: held keyboard scroll stopped before release at {:.3} (dir {dir}, limit {:.3})", after[1], lim[1]));
                }
                t.mode = Mode::Idle;
                t.prev = None;
                return Ok(());
            }
            Err(format!("{ctx}: held scroll state without key scroll"))
        }
        Mode::Glide { goal } => {
            if !key_scrolling(rt) {
                return Err(format!("{ctx}: expected a keyboard glide before the frame"));
            }
            if key_held(rt) {
                return Err(format!("{ctx}: keyboard glide still marked held"));
            }
            rt.frame(dt);
            followed(rt, synced)?;
            check_bounds(rt, ctx)?;
            let after = scroll(rt);
            let tol = landing_tol(rt);
            let s = (goal - before[1]).signum();
            if s != 0.0 && (after[1] - before[1]) * s < -0.01 {
                return Err(format!("{ctx}: keyboard glide reversed from {:.3} to {:.3} toward {goal:.3}", before[1], after[1]));
            }
            if (s > 0.0 && after[1] > goal + tol) || (s < 0.0 && after[1] < goal - tol) {
                return Err(format!("{ctx}: keyboard glide overshot {goal:.3}: {:.3}", after[1]));
            }
            if (after[0] - before[0]).abs() > 0.01 {
                return Err(format!("{ctx}: vertical keyboard glide moved x from {:.3} to {:.3}", before[0], after[0]));
            }
            if motion(rt) {
                return Err(format!("{ctx}: wheel motion started during a keyboard glide"));
            }
            if key_scrolling(rt) {
                if key_held(rt) {
                    return Err(format!("{ctx}: gliding keyboard scroll became held"));
                }
                t.glide_frames += frame_weight(dt);
                if t.glide_frames > 30.0 {
                    return Err(format!("{ctx}: keyboard glide to {goal:.3} still scrolling at {:.3} after {:.0} 60 Hz frames", after[1], t.glide_frames));
                }
            } else {
                if (after[1] - goal).abs() > tol {
                    return Err(format!("{ctx}: keyboard glide to {goal:.3} landed at {:.3}", after[1]));
                }
                t.mode = Mode::Idle;
                t.prev = None;
            }
            Ok(())
        }
    }
}

/// One frame that must stop any in-flight keyboard scroll before advancing, moving nothing.
fn stop_frame(rt: &mut Rt, t: &mut Track, dt: f64, ctx: &str) -> Result<(), String> {
    let before = scroll(rt);
    let synced = off_sync(rt);
    rt.frame(dt);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on"));
    }
    if motion(rt) {
        return Err(format!("{ctx}: wheel motion active"));
    }
    let after = scroll(rt);
    if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
        return Err(format!("{ctx}: the view moved from {before:?} to {after:?} while stopping"));
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    Ok(())
}

fn press_arrow(rt: &mut Rt, t: &mut Track, down_dir: bool, ctx: &str) -> Result<(), String> {
    let key = if down_dir { Key::Down } else { Key::Up };
    let dir: i8 = if down_dir { 1 } else { -1 };
    let before = scroll(rt);
    let lim = limits(rt);
    let base = before[1].clamp(0.0, lim[1]);
    let target = (base + f32::from(dir) * LINE).clamp(0.0, lim[1]);
    let snapped = (target * scaling(rt)).round() / scaling(rt);
    let apart = (target - base) * f32::from(dir) > 1e-4;
    let synced = off_sync(rt);
    let glide = t.smooth && !t.reduced;
    let ev = KeyEvent { key, mods: Mods::default() };
    rt.key(ev);
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    let after = scroll(rt);
    let delta = (after[1] - before[1]) * f32::from(dir);
    if (after[0] - before[0]).abs() > 0.01 {
        return Err(format!("{ctx}: vertical arrow moved x from {:.3} to {:.3}", before[0], after[0]));
    }
    let tol = landing_tol(rt);
    if !apart {
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: an arrow press at the end started a scroll"));
        }
        if (after[1] - snapped).abs() > 0.01 {
            return Err(format!("{ctx}: an arrow press at the end went from {:.3} to {:.3} (expected {snapped:.3})", before[1], after[1]));
        }
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        return Ok(());
    }
    if glide {
        if !key_scrolling(rt) || !key_held(rt) {
            return Err(format!("{ctx}: a fresh arrow press did not start a held keyboard scroll"));
        }
        if motion(rt) {
            return Err(format!("{ctx}: an arrow press started a wheel notch"));
        }
        if delta < -0.01 {
            return Err(format!("{ctx}: an arrow press moved opposite its direction from {:.3} to {:.3}", before[1], after[1]));
        }
        if (after[1] - snapped) * f32::from(dir) > 0.01 {
            return Err(format!("{ctx}: an arrow press overshot {snapped:.3}: {:.3}", after[1]));
        }
        if snapped != before[1] && delta < 0.5 / scaling(rt) {
            return Err(format!("{ctx}: an arrow press did not move on its first frame (from {:.3} to {:.3})", before[1], after[1]));
        }
        if (target - before[1]).abs() > 2.0 && (after[1] - target) * f32::from(dir) >= -0.25 {
            return Err(format!("{ctx}: an arrow press jumped to {:.3} on its first frame (from {:.3} to {target:.3})", after[1], before[1]));
        }
        t.mode = Mode::Held { dir };
        t.held_for = 0.0;
        t.last_repeat = None;
        t.repeat_gap = None;
        t.prev = Some((delta, FRAME));
        t.glide_frames = 0.0;
        t.releasing = false;
    } else {
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: an instant arrow press left scroll motion active"));
        }
        if (after[1] - target).abs() > tol {
            return Err(format!("{ctx}: an instant arrow press landed at {:.3}, expected {target:.3}", after[1]));
        }
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
    }
    Ok(())
}

fn release_arrow(rt: &mut Rt, t: &mut Track, down_dir: bool, ctx: &str) -> Result<(), String> {
    let ev = KeyEvent { key: if down_dir { Key::Down } else { Key::Up }, mods: Mods::default() };
    if let Mode::Held { .. } = t.mode {
        if !key_scrolling(rt) || !key_held(rt) {
            return Err(format!("{ctx}: expected a held keyboard scroll before release"));
        }
        t.releasing = true;
        rt.key_up(ev);
        advance(rt, t, FRAME, ctx)?;
        if key_held(rt) {
            return Err(format!("{ctx}: the released key still holds its scroll"));
        }
        while matches!(t.mode, Mode::Glide { .. }) {
            advance(rt, t, FRAME, ctx)?;
        }
        if key_scrolling(rt) {
            return Err(format!("{ctx}: keyboard scroll still active after release"));
        }
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    } else {
        let before = scroll(rt);
        let synced = off_sync(rt);
        rt.key_up(ev);
        rt.frame(FRAME);
        followed(rt, synced)?;
        check_bounds(rt, ctx)?;
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: a key release woke a keyboard scroll"));
        }
        let after = scroll(rt);
        if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
            return Err(format!("{ctx}: a key release moved the view from {before:?} to {after:?}"));
        }
        t.mode = Mode::Idle;
        t.prev = None;
    }
    t.held = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    Ok(())
}

fn arrow_down(rt: &mut Rt, t: &mut Track, down_dir: bool, ctx: &str) -> Result<(), String> {
    if t.held == Some(down_dir) {
        return Ok(());
    }
    if let Some(prev) = t.held {
        release_arrow(rt, t, prev, ctx)?;
    }
    ensure_focus(rt, t)?;
    press_arrow(rt, t, down_dir, ctx)?;
    t.held = Some(down_dir);
    Ok(())
}

fn arrow_up(rt: &mut Rt, t: &mut Track, down_dir: bool, ctx: &str) -> Result<(), String> {
    if t.held != Some(down_dir) {
        return Ok(());
    }
    release_arrow(rt, t, down_dir, ctx)
}

fn arrow_tap(rt: &mut Rt, t: &mut Track, down_dir: bool, ctx: &str) -> Result<(), String> {
    if let Some(prev) = t.held {
        release_arrow(rt, t, prev, ctx)?;
    }
    ensure_focus(rt, t)?;
    let before = scroll(rt);
    let lim = limits(rt);
    let dir: i8 = if down_dir { 1 } else { -1 };
    let target = (before[1] + f32::from(dir) * LINE).clamp(0.0, lim[1]);
    press_arrow(rt, t, down_dir, ctx)?;
    t.held = Some(down_dir);
    release_arrow(rt, t, down_dir, ctx)?;
    let tol = landing_tol(rt);
    let after = scroll(rt);
    if (after[1] - target).abs() > tol {
        return Err(format!("{ctx}: a tap of Key::{} landed at {:.3}, expected {target:.3}", if down_dir { "Down" } else { "Up" }, after[1]));
    }
    if (after[0] - before[0]).abs() > 0.01 {
        return Err(format!("{ctx}: a vertical tap moved x from {:.3} to {:.3}", before[0], after[0]));
    }
    Ok(())
}

fn repeat_arrow(rt: &mut Rt, t: &mut Track, planted: bool, ctx: &str) -> Result<(), String> {
    let Some(down_dir) = t.held else { return Ok(()) };
    let key = if down_dir { Key::Down } else { Key::Up };
    let dir: i8 = if down_dir { 1 } else { -1 };
    if planted && matches!(t.mode, Mode::Held { .. } | Mode::Glide { .. }) {
        let before = scroll(rt);
        let synced = off_sync(rt);
        rt.state.notch(0.0, f32::from(dir) * LINE, rt.clock());
        rt.frame(FRAME);
        followed(rt, synced)?;
        check_bounds(rt, ctx)?;
        if motion(rt) {
            return Err(format!("{ctx}: a held key's repeat started a wheel notch glide"));
        }
        if key_scrolling(rt) || key_held(rt) {
            return Err(format!("{ctx}: a held key's repeat reset its keyboard scroll"));
        }
        if let Mode::Held { .. } = t.mode {
            let after = scroll(rt);
            let delta = (after[1] - before[1]) * f32::from(dir);
            let max_step = CRUISE_VEL * FRAME as f32 + 2.0;
            if delta > max_step {
                return Err(format!("{ctx}: a held key's repeat jumped {delta:.3} pt in one frame (max {max_step:.3})"));
            }
            if let Some((pd, pdt)) = t.prev
                && (FRAME - pdt).abs() < 1e-9
            {
                let max_accel = 6400.0 * (FRAME * FRAME) as f32 + 2.5;
                if delta - pd > max_accel {
                    return Err(format!("{ctx}: a held key's repeat sawtooth: delta {delta:.3} after {pd:.3} (max {max_accel:.3})"));
                }
            }
            return Err(format!("{ctx}: a held key's repeat stopped its hold"));
        }
        return Ok(());
    }
    let ev = KeyEvent { key: key.clone(), mods: Mods::default() };
    let physical = if down_dir { PhysicalKeyCode::ArrowDown } else { PhysicalKeyCode::ArrowUp };
    let input = PhysicalInput::Key { key: physical, mods: Mods::default(), pressed: true, repeat: true, text: None, consumed_mods: Mods::default() };
    match t.mode {
        Mode::Held { .. } => {
            rt.physical_key_input(input, ev, None);
            advance(rt, t, FRAME, ctx)?;
            if matches!(t.mode, Mode::Held { .. }) {
                let now = rt.clock();
                if let Some(prev) = t.last_repeat {
                    let gap = now - prev;
                    if gap.is_finite() && gap > 0.001 && gap < 2.0 {
                        t.repeat_gap = Some(gap);
                    }
                }
                t.last_repeat = Some(now);
            }
            Ok(())
        }
        Mode::Idle if !t.smooth || t.reduced => {
            ensure_focus(rt, t)?;
            let before = scroll(rt);
            let lim = limits(rt);
            let target = (before[1] + f32::from(dir) * LINE).clamp(0.0, lim[1]);
            let synced = off_sync(rt);
            rt.physical_key_input(input, ev, None);
            rt.frame(FRAME);
            followed(rt, synced)?;
            check_bounds(rt, ctx)?;
            if key_scrolling(rt) || key_held(rt) || motion(rt) {
                return Err(format!("{ctx}: an instant key repeat left scroll motion active"));
            }
            let after = scroll(rt);
            let tol = landing_tol(rt);
            if (after[1] - target).abs() > tol {
                return Err(format!("{ctx}: an instant key repeat landed at {:.3}, expected {target:.3}", after[1]));
            }
            if (after[0] - before[0]).abs() > 0.01 {
                return Err(format!("{ctx}: an instant key repeat moved x from {:.3} to {:.3}", before[0], after[0]));
            }
            t.mode = Mode::Idle;
            t.prev = None;
            Ok(())
        }
        Mode::Idle => {
            rt.physical_key_input(input, ev, None);
            advance(rt, t, FRAME, ctx)
        }
        Mode::Glide { .. } => {
            // A repeat after the watchdog released a hold must be ignored without restarting it.
            rt.physical_key_input(input, ev, None);
            advance(rt, t, FRAME, ctx)?;
            if key_held(rt) {
                return Err(format!("{ctx}: a stale key repeat restarted a hold while gliding"));
            }
            Ok(())
        }
    }
}

fn page_tap(rt: &mut Rt, t: &mut Track, down: bool, space: bool, ctx: &str) -> Result<(), String> {
    if let Some(prev) = t.held {
        release_arrow(rt, t, prev, ctx)?;
    }
    ensure_focus(rt, t)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: scroll was already moving before a page key"));
    }
    let before = scroll(rt);
    let lim_y = limits(rt)[1];
    let base_y = before[1].clamp(0.0, lim_y);
    let target = page_target(rt, down);
    let dir: i8 = if down { 1 } else { -1 };
    let apart = (target - base_y) * f32::from(dir) > 1e-4;
    let glide = t.smooth && !t.reduced;
    let on_release = space && down;
    let ev = if space {
        KeyEvent { key: Key::Text(" ".into()), mods: if down { Mods::default() } else { Mods { shift: true, ..Mods::default() } } }
    } else {
        KeyEvent { key: if down { Key::PageDown } else { Key::PageUp }, mods: Mods::default() }
    };
    let synced = off_sync(rt);
    rt.key(ev.clone());
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    let after_down = scroll(rt);
    let tol = landing_tol(rt);
    if on_release {
        if (after_down[1] - before[1]).abs() > 0.01 {
            return Err(format!("{ctx}: Space moved the view on key down from {:.3} to {:.3}", before[1], after_down[1]));
        }
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: Space started scrolling before release"));
        }
    } else if glide && apart {
        if !key_scrolling(rt) || key_held(rt) {
            return Err(format!("{ctx}: a page key did not start a glide"));
        }
        if motion(rt) {
            return Err(format!("{ctx}: a page key started a wheel notch"));
        }
        let step = (after_down[1] - before[1]) * f32::from(dir);
        if step < -0.01 {
            return Err(format!("{ctx}: a page glide reversed from {:.3} to {:.3}", before[1], after_down[1]));
        }
        if (target - base_y) * f32::from(dir) > 24.0 && step <= 0.0 {
            return Err(format!("{ctx}: a page glide did not move on its first frame"));
        }
        if (after_down[1] - target) * f32::from(dir) > tol {
            return Err(format!("{ctx}: a page glide overshot {target:.3} on its first frame: {:.3}", after_down[1]));
        }
    } else if !glide {
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: an instant page key left scroll motion active"));
        }
        if (after_down[1] - target).abs() > tol {
            return Err(format!("{ctx}: an instant page key landed at {:.3}, expected {target:.3}", after_down[1]));
        }
    }
    let synced = off_sync(rt);
    rt.key_up(ev);
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    let after_up = scroll(rt);
    if (after_up[0] - before[0]).abs() > 0.01 {
        return Err(format!("{ctx}: a vertical page key moved x from {:.3} to {:.3}", before[0], after_up[0]));
    }
    if glide {
        if !apart {
            if (after_up[1] - before[1]).abs() > 0.01 || key_scrolling(rt) || key_held(rt) {
                return Err(format!("{ctx}: a page key at the end moved from {:.3} to {:.3}", before[1], after_up[1]));
            }
            t.mode = Mode::Idle;
            t.prev = None;
            t.releasing = false;
            t.glide_frames = 0.0;
            for _ in 0..2 {
                advance(rt, t, FRAME, ctx)?;
            }
            return Ok(());
        }
        if key_held(rt) {
            return Err(format!("{ctx}: a page glide is still held"));
        }
        if !key_scrolling(rt) {
            if (after_up[1] - target).abs() > tol {
                return Err(format!("{ctx}: a page glide stopped at {:.3}, expected {target:.3}", after_up[1]));
            }
            t.mode = Mode::Idle;
            t.prev = None;
            t.releasing = false;
            t.glide_frames = 0.0;
            for _ in 0..2 {
                advance(rt, t, FRAME, ctx)?;
            }
            return Ok(());
        }
        if motion(rt) {
            return Err(format!("{ctx}: a page glide turned into a wheel notch"));
        }
        let to = rt.state.tab().and_then(|tab| tab.view.key_scroll_to()).map(|to| to[1])
            .ok_or_else(|| format!("{ctx}: a page glide has no target"))?;
        if (to - target).abs() > tol {
            return Err(format!("{ctx}: a page glide heads to {to:.3}, expected {target:.3}"));
        }
        if (after_up[1] - before[1]) * f32::from(dir) < -0.01 {
            return Err(format!("{ctx}: a page glide reversed from {:.3} to {:.3}", before[1], after_up[1]));
        }
        if (after_up[1] - target) * f32::from(dir) > tol {
            return Err(format!("{ctx}: a page glide overshot {target:.3}: {:.3}", after_up[1]));
        }
        t.mode = Mode::Glide { goal: target };
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 1.0;
        while matches!(t.mode, Mode::Glide { .. }) {
            advance(rt, t, FRAME, ctx)?;
        }
        if (y(rt) - target).abs() > tol {
            return Err(format!("{ctx}: a page glide landed at {:.3}, expected {target:.3}", y(rt)));
        }
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    } else {
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: an instant page key left scroll motion active after release"));
        }
        if (after_up[1] - target).abs() > tol {
            return Err(format!("{ctx}: an instant page key landed at {:.3}, expected {target:.3}", after_up[1]));
        }
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    }
    Ok(())
}

fn blur(rt: &mut Rt, t: &mut Track, planted: bool, ctx: &str) -> Result<(), String> {
    if !t.focused {
        return Ok(());
    }
    let before = scroll(rt);
    let synced = off_sync(rt);
    if planted {
        rt.state.clear_bars();
        rt.invalidate();
    } else {
        t.held = None;
        rt.window_focus(false);
        t.focused = false;
    }
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on after the window lost focus"));
    }
    if !planted {
        if rt.state.window_focused {
            return Err(format!("{ctx}: the window still reports focus after a blur"));
        }
        let after = scroll(rt);
        if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
            return Err(format!("{ctx}: the view moved on blur from {before:?} to {after:?}"));
        }
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    for _ in 0..3 {
        let before = scroll(rt);
        let synced = off_sync(rt);
        rt.frame(FRAME);
        followed(rt, synced)?;
        check_bounds(rt, ctx)?;
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: keyboard scroll active after the window lost focus"));
        }
        let after = scroll(rt);
        if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
            return Err(format!("{ctx}: the view moved after the window lost focus from {before:?} to {after:?}"));
        }
    }
    Ok(())
}

fn focus(rt: &mut Rt, t: &mut Track) -> Result<(), String> {
    if t.focused && rt.state.window_focused {
        return Ok(());
    }
    ensure_focus(rt, t)?;
    for _ in 0..2 {
        advance(rt, t, FRAME, "after focus")?;
    }
    Ok(())
}

fn press_action(rt: &mut Rt, t: &mut Track, ctx: &str) -> Result<(), String> {
    let key = match &rt.state.split {
        Some(sp) if split::two(&rt.state) => format!("pane-body-{}", sp.focus),
        _ => "canvas".to_string(),
    };
    let rect = rt.presented(&key).ok_or(format!("no {key}"))?.0;
    let x = rect[0] + 2.0;
    let yy = rect[1] + rect[3] * 0.5;
    rt.pointer_move(x, yy);
    rt.pointer_down(x, yy);
    // Rune polls the elapsed frame before draining queued pointer input, so the press stops
    // scrolling on this frame (matching wheel_glide) and subsequent frames must stay still.
    let synced = off_sync(rt);
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on after a press"));
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    rt.cancel_pointer();
    for _ in 0..2 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn zoom_action(rt: &mut Rt, t: &mut Track, up: bool, ctx: &str) -> Result<(), String> {
    ensure_focus(rt, t)?;
    let synced = off_sync(rt);
    rt.key(KeyEvent { key: Key::Text(if up { "+" } else { "-" }.into()), mods: primary_mod() });
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on after a zoom"));
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    for _ in 0..2 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn wheel_action(rt: &mut Rt, t: &mut Track, down: bool, ctx: &str) -> Result<(), String> {
    let (x, yy) = middle(rt)?;
    let before = scroll(rt);
    let lim = limits(rt);
    let synced = off_sync(rt);
    rt.pointer_move(x, yy);
    let dy = if down { -40.0 } else { 40.0 };
    rt.wheel_event(WheelEvent::new(0.0, dy).at(x, yy).precise(true));
    rt.frame(FRAME);
    followed(rt, synced)?;
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on after a wheel"));
    }
    let after = scroll(rt);
    let dir: i8 = if down { 1 } else { -1 };
    let delta = (after[1] - before[1]) * f32::from(dir);
    if delta < -0.01 {
        return Err(format!("{ctx}: a wheel moved opposite its direction from {:.3} to {:.3}", before[1], after[1]));
    }
    if delta < 0.5 {
        let at_edge = if dir > 0 { before[1] >= lim[1] - landing_tol(rt) } else { before[1] <= landing_tol(rt) };
        if !at_edge {
            return Err(format!("{ctx}: a wheel did not move the view from {:.3} to {:.3}", before[1], after[1]));
        }
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    for _ in 0..2 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn find_interrupt(rt: &mut Rt, t: &mut Track, ctx: &str) -> Result<(), String> {
    rt.update(|s, tx| commands::open_search(s, tx));
    rt.invalidate();
    stop_frame(rt, t, FRAME, ctx)?;
    if !rt.state.search_open {
        return Err(format!("{ctx}: Find did not open"));
    }
    let before = scroll(rt);
    rt.update(|_, tx| tx.focus("search", true));
    rt.frame(FRAME);
    rt.frame(FRAME);
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on in Find"));
    }
    let after = scroll(rt);
    if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
        return Err(format!("{ctx}: the view moved while Find was focused from {before:?} to {after:?}"));
    }
    rt.update(|s, _| commands::close_search(s));
    rt.invalidate();
    rt.frame(FRAME);
    rt.update(|_, tx| tx.blur());
    rt.frame(FRAME);
    check_bounds(rt, ctx)?;
    if key_scrolling(rt) || key_held(rt) || motion(rt) {
        return Err(format!("{ctx}: keyboard scroll carried on after Find closed"));
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    for _ in 0..2 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn switch_tab(rt: &mut Rt, t: &mut Track, folder: &Path, ctx: &str) -> Result<(), String> {
    if rt.state.split.is_some() {
        return Ok(());
    }
    let check_stopped = |rt: &Rt, label: &str| -> Result<(), String> {
        if rt.state.tabs.iter().any(|tab| {
            tab.view.key_scrolling()
                || tab.view.key_scroll_held()
                || tab.second.as_ref().is_some_and(|v| v.key_scrolling() || v.key_scroll_held())
        }) {
            return Err(format!("{label}: keyboard scroll carried on after switching tabs"));
        }
        Ok(())
    };
    if rt.state.tabs.len() < 2 {
        rt.state.open_path(folder.join(name(super::FORMS)));
        settle(rt);
        if rt.state.tabs.len() < 2 {
            return Err(format!("{ctx}: opening a second tab did not make one"));
        }
        if rt.state.active == 0 {
            return Err(format!("{ctx}: opening a second tab did not switch to it"));
        }
        check_stopped(rt, ctx)?;
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        check_bounds(rt, ctx)?;
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    }
    if rt.state.active == 0 {
        rt.state.activate(1);
        settle(rt);
        check_stopped(rt, ctx)?;
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        check_bounds(rt, ctx)?;
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    }
    rt.state.activate(0);
    settle(rt);
    if rt.state.active != 0 {
        return Err(format!("{ctx}: did not return to the first tab"));
    }
    check_stopped(rt, ctx)?;
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    check_bounds(rt, ctx)?;
    for _ in 0..2 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn toggle_split(rt: &mut Rt, t: &mut Track, ctx: &str) -> Result<(), String> {
    let check_stopped = |rt: &Rt, label: &str| -> Result<(), String> {
        if rt.state.tabs.iter().any(|tab| {
            tab.view.key_scrolling()
                || tab.view.key_scroll_held()
                || tab.second.as_ref().is_some_and(|v| v.key_scrolling() || v.key_scroll_held())
        }) {
            return Err(format!("{label}: keyboard scroll carried on through a split change"));
        }
        Ok(())
    };
    if !split::two(&rt.state) {
        rt.state.stop_key_scroll();
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        split::separate(&mut rt.state);
        split::toggle(&mut rt.state);
        split::pick_this(&mut rt.state);
        if !split::synced(&rt.state) {
            split::toggle_sync(&mut rt.state);
        }
        settle(rt);
        if !split::two(&rt.state) {
            return Err(format!("{ctx}: the split did not show two panes"));
        }
        if !split::synced(&rt.state) {
            return Err(format!("{ctx}: the split did not sync"));
        }
        check_stopped(rt, ctx)?;
        check_bounds(rt, ctx)?;
        if let Some((off, _)) = off_sync(rt)
            && off > 1.0
        {
            return Err(format!("{ctx}: the synced split starts {off:.3} pt out of sync"));
        }
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    } else {
        let was = split::synced(&rt.state);
        rt.state.stop_key_scroll();
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        split::toggle_sync(&mut rt.state);
        settle(rt);
        if split::synced(&rt.state) == was {
            return Err(format!("{ctx}: split sync did not toggle"));
        }
        check_stopped(rt, ctx)?;
        check_bounds(rt, ctx)?;
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    }
    Ok(())
}

fn smooth_action(rt: &mut Rt, t: &mut Track, on: bool, ctx: &str) -> Result<(), String> {
    let before = scroll(rt);
    let same = t.smooth == on;
    rt.update(|s, tx| app::set_smooth_scroll(s, on, tx));
    rt.invalidate();
    if app::smooth_scroll() != on {
        return Err(format!("{ctx}: Smooth scrolling reads {} after setting {on}", app::smooth_scroll()));
    }
    let after = scroll(rt);
    if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
        return Err(format!("{ctx}: the view moved setting Smooth scrolling to {on} from {before:?} to {after:?}"));
    }
    t.smooth = on;
    if same {
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
        return Ok(());
    }
    t.mode = Mode::Idle;
    t.prev = None;
    t.releasing = false;
    t.glide_frames = 0.0;
    for _ in 0..3 {
        advance(rt, t, FRAME, ctx)?;
    }
    Ok(())
}

fn reduce_action(rt: &mut Rt, t: &mut Track, on: bool, ctx: &str) -> Result<(), String> {
    let same = t.reduced == on;
    rt.set_system_reduced_motion(on);
    rt.invalidate();
    if same {
        advance(rt, t, FRAME, ctx)?;
        if rt.state.reduced_motion.get() != on {
            return Err(format!("{ctx}: the app did not see Reduce Motion stay {}", if on { "on" } else { "off" }));
        }
        advance(rt, t, FRAME, ctx)?;
        return Ok(());
    }
    if on {
        let was_idle = matches!(t.mode, Mode::Idle);
        let before = scroll(rt);
        let synced = off_sync(rt);
        rt.frame(FRAME);
        followed(rt, synced)?;
        check_bounds(rt, ctx)?;
        if was_idle {
            if key_scrolling(rt) || key_held(rt) || motion(rt) {
                return Err(format!("{ctx}: keyboard scroll started turning Reduce Motion on"));
            }
            let after = scroll(rt);
            if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
                return Err(format!("{ctx}: the view moved turning Reduce Motion on from {before:?} to {after:?}"));
            }
        }
        if !rt.state.reduced_motion.get() {
            return Err(format!("{ctx}: the app did not see Reduce Motion turn on"));
        }
        t.reduced = on;
        if was_idle {
            t.mode = Mode::Idle;
            t.prev = None;
            t.releasing = false;
            for _ in 0..3 {
                advance(rt, t, FRAME, ctx)?;
            }
        } else {
            stop_frame(rt, t, FRAME, ctx)?;
            for _ in 0..2 {
                advance(rt, t, FRAME, ctx)?;
            }
        }
    } else {
        let before = scroll(rt);
        let synced = off_sync(rt);
        rt.frame(FRAME);
        followed(rt, synced)?;
        check_bounds(rt, ctx)?;
        if key_scrolling(rt) || key_held(rt) || motion(rt) {
            return Err(format!("{ctx}: keyboard scroll carried on turning Reduce Motion off"));
        }
        if rt.state.reduced_motion.get() != on {
            return Err(format!("{ctx}: the app did not see Reduce Motion turn off"));
        }
        let after = scroll(rt);
        if (after[0] - before[0]).abs() > 0.01 || (after[1] - before[1]).abs() > 0.01 {
            return Err(format!("{ctx}: the view moved turning Reduce Motion off from {before:?} to {after:?}"));
        }
        t.reduced = on;
        t.mode = Mode::Idle;
        t.prev = None;
        t.releasing = false;
        t.glide_frames = 0.0;
        for _ in 0..2 {
            advance(rt, t, FRAME, ctx)?;
        }
    }
    Ok(())
}

fn apply(rt: &mut Rt, t: &mut Track, folder: &Path, action: Action, bug: Option<&str>) -> Result<(), String> {
    let planted_blur = bug == Some(BUG_STUCK_ON_BLUR);
    let planted_repeat = bug == Some(BUG_REPEAT_SAWTOOTH);
    match action {
        Action::ArrowDown { down } => arrow_down(rt, t, down, "arrow key"),
        Action::ArrowUp { down } => arrow_up(rt, t, down, "arrow release"),
        Action::ArrowTap { down } => arrow_tap(rt, t, down, "arrow tap"),
        Action::ArrowRepeat => repeat_arrow(rt, t, planted_repeat, "arrow repeat"),
        Action::Page { down, space } => page_tap(rt, t, down, space, "page key"),
        Action::Frames { n, hz120 } => {
            let dt = if hz120 { FRAME_120 } else { FRAME };
            for _ in 0..n {
                advance(rt, t, dt, "frames")?;
            }
            Ok(())
        }
        Action::Blur => blur(rt, t, planted_blur, "blur"),
        Action::Focus => focus(rt, t),
        Action::Press => press_action(rt, t, "press"),
        Action::Zoom { up } => zoom_action(rt, t, up, "zoom"),
        Action::Wheel { down } => wheel_action(rt, t, down, "wheel"),
        Action::FindInterrupt => find_interrupt(rt, t, "find"),
        Action::SwitchTab => switch_tab(rt, t, folder, "switch tab"),
        Action::ToggleSplitSync => toggle_split(rt, t, "split"),
        Action::Smooth { on } => smooth_action(rt, t, on, "smooth scroll"),
        Action::Reduce { on } => reduce_action(rt, t, on, "reduce motion"),
    }
}

impl Host for KbScroll {
    type App = Kb;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Kb, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        write_fixtures(&dir)?;
        let app = Desktop::start(dir.clone())?;
        let open_dir = dir.clone();
        app.run(move |rt| {
            rt.state.open_path(open_dir.join(name(MULTI)));
            settle(rt);
            finish_tiles(&mut rt.state)?;
            settle(rt);
            rt.update(|_, tx| tx.blur());
            rt.update(|s, tx| app::set_smooth_scroll(s, true, tx));
            rt.invalidate();
            settle(rt);
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Kb { app, track: Arc::default(), dir })
    }

    fn act(&self, app: &mut Kb, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let track = app.track.clone();
        let dir = app.dir.clone();
        app.app
            .run(move |rt| {
                let mut t = track.lock().map_err(|_| "the track is poisoned".to_string())?;
                apply(rt, &mut t, &dir, action, bug.as_deref())?;
                Ok(snap(rt))
            })
            .map(drop)
            .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for KbScroll {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Arrow keys scroll smoothly while held with repeats that never jump or reset speed, taps and page keys land exactly on their targets, blur, press, zoom, wheel, Find, tab switches, smooth-scroll off and Reduce Motion stop motion at once, and a synced pane follows every frame".into()),
            max_steps: Some(28),
            bug: Some(BUG_STUCK_ON_BLUR.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, KbScroll)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        let mut c = Vec::new();
        for down in [true, false] {
            c.push(Choice::exact(ArrowDown { down }).weight(if down { 12 } else { 7 }));
            c.push(Choice::exact(ArrowUp { down }).weight(8));
            c.push(Choice::exact(ArrowTap { down }).weight(8));
            c.push(Choice::exact(Page { down, space: false }).weight(4));
            c.push(Choice::exact(Page { down, space: true }).weight(4));
            c.push(Choice::exact(Smooth { on: down }).weight(1));
            c.push(Choice::exact(Reduce { on: down }).weight(1));
            c.push(Choice::exact(Zoom { up: down }).weight(1));
            c.push(Choice::exact(Wheel { down }).weight(2));
        }
        c.push(Choice::exact(ArrowRepeat).weight(14));
        for n in [1, 3, 8, 20] {
            c.push(Choice::exact(Frames { n, hz120: false }).weight(4));
        }
        for n in [2, 8, 20] {
            c.push(Choice::exact(Frames { n, hz120: true }).weight(2));
        }
        c.push(Choice::exact(Blur).weight(3));
        c.push(Choice::exact(Focus).weight(2));
        c.push(Choice::exact(Press).weight(1));
        c.push(Choice::exact(FindInterrupt).weight(1));
        c.push(Choice::exact(SwitchTab).weight(1));
        c.push(Choice::exact(ToggleSplitSync).weight(1));
        c
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}
