//! Linux/BSD Wayland touchpad scrolling (#707) through the real desktop app on Rune's headless
//! Runtime: sub-pixel deltas accumulate without stalling, phased flicks coast smoothly along the
//! exponential curve after `GesturePhase::Ended` without reversing or overshooting, resting
//! fingers before lifting or native `momentum == true` events never start a synthetic coast,
//! Reduce Motion disables/stops coasting, new touch (`Began`)/press/jump/zoom cancel coasting
//! immediately, and synced split panes follow every frame.
//!
//! --plant-bug (`linux-touchpad-no-coast`) cancels the release phase as the pre-#707 code left
//! Linux Wayland without post-lift momentum. `--bug-name linux-touchpad-drops-subpixel` routes
//! sub-pixel crawl deltas through raw `App::pan` (snapping every delta without fractional carry).

use super::{Desktop, FRAME, MULTI, finish_tiles, name, primary_mod, settle, snap, write_fixtures};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::rune::{GesturePhase, Key, KeyEvent, Runtime, WheelEvent};
use reader_desktop::split;
use reader_desktop::tab::View;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-linux-touchpad";
const BUG_NO_COAST: &str = "linux-touchpad-no-coast";
const BUG_DROPS_SUBPIXEL: &str = "linux-touchpad-drops-subpixel";
/// Upper bound on 60 Hz coast frames from `MAX_COAST_VELOCITY` (8000 pt/s) to 1 pt/s at
/// `SCROLL_DECAY = 2.002`: `ln(8000)/2.002 * 60 ≈ 269` frames, plus margin.
const MAX_COAST_FRAMES: u32 = 360;

type Rt = Runtime<App>;

pub(super) struct LinuxTouchpadScroll;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    /// Slow sub-pixel touchpad crawl (`0.35 pt` per event at 1x scale, below 0.5 px).
    SubpixelCrawl { down: bool, steps: u8 },
    /// Phased Wayland touchpad flick (`Began -> Moved.. -> Ended`, `momentum == false`).
    Flick { down: bool, delta: u8 },
    /// Step `n` frames at 60 Hz and verify coasting invariants.
    Frames { n: u8 },
    /// Put fingers back down (`Began`, zero delta) to catch an active coast.
    TouchCatch,
    /// Move then rest fingers > FLING_HOLD (0.12 s) before lifting: must stop dead.
    HoldStop { down: bool },
    /// Native OS momentum stream (`momentum == true`): must never start a second synthetic coast.
    NativeMomentum { down: bool },
    Jump { page: u8 },
    Zoom { up: bool },
    Press,
    Reduce { on: bool },
    Split,
}

#[derive(Default)]
struct Track {
    /// Expected coast sign (`+1` down, `-1` up) when a synthetic coast is active.
    coast_dir: i8,
    coast_frames: u32,
    reduced: bool,
}

pub(super) struct Touchpad {
    app: Desktop,
    track: Arc<Mutex<Track>>,
}

fn y(rt: &Rt) -> f32 {
    rt.state.tab().map_or(0.0, |t| t.view.scroll[1])
}

fn coasting(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.view.coasting())
}

fn bottom(rt: &Rt) -> f32 {
    rt.state.tab().map_or(0.0, |t| (t.view.layout.height - rt.state.viewport[1]).max(0.0))
}

fn middle(rt: &Rt) -> Result<(f32, f32), String> {
    let key = match &rt.state.split {
        Some(sp) if split::two(&rt.state) => format!("pane-body-{}", sp.focus),
        _ => "canvas".to_string(),
    };
    let r = rt.presented(&key).ok_or(format!("no {key}"))?.0;
    Ok((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5))
}

fn off_sync(rt: &Rt) -> Option<(f32, f32)> {
    let s = &rt.state;
    let sp = s.split.as_ref().filter(|_| split::two(s))?;
    let (lock, tab, (_, other)) = (sp.sync?, s.tab()?, split::other_view(s)?);
    let lead = split::pos(&tab.view.layout, tab.view.scroll, s.viewport)?;
    let want = split::scroll_for(&other.layout, split::follow(lead, lock, sp.focus), other.viewport);
    Some(((want[1] - other.scroll[1]).abs(), want[1]))
}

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

fn step_frame(rt: &mut Rt, t: &mut Track) -> Result<(), String> {
    let (was, synced) = (y(rt), off_sync(rt));
    rt.frame(FRAME);
    let now = y(rt);
    if t.coast_dir != 0 {
        followed(rt, synced)?;
        let delta = now - was;
        if t.coast_dir > 0 && delta < -0.5 {
            return Err(format!("downward touchpad coast moved backwards from {was} to {now}"));
        }
        if t.coast_dir < 0 && delta > 0.5 {
            return Err(format!("upward touchpad coast moved backwards from {was} to {now}"));
        }
        let max = bottom(rt);
        if now < -0.5 || now > max + 0.5 {
            return Err(format!("touchpad coast overshot bounds [0, {max}] to {now}"));
        }
        if coasting(rt) {
            t.coast_frames += 1;
            if t.coast_frames > MAX_COAST_FRAMES {
                return Err(format!("touchpad coast did not land within {MAX_COAST_FRAMES} frames (at {now})"));
            }
        } else {
            t.coast_dir = 0;
            t.coast_frames = 0;
        }
    } else {
        if (now - was).abs() > 0.5 {
            return Err(format!("view moved on its own without coasting from {was} to {now}"));
        }
        if coasting(rt) {
            return Err("unexpected coast active when none was started".into());
        }
    }
    Ok(())
}

fn ended(rt: &Rt, t: &mut Track, what: &str) -> Result<(), String> {
    if coasting(rt) {
        return Err(format!("touchpad coast carried on after {what}"));
    }
    t.coast_dir = 0;
    t.coast_frames = 0;
    Ok(())
}

fn send_wheel(rt: &mut Rt, x: f32, yy: f32, dy: f32, phase: GesturePhase, momentum: bool, cancelled: bool) {
    rt.pointer_move(x, yy);
    let t = rt.clock();
    rt.wheel_event(
        WheelEvent::new(0.0, dy)
            .at(x, yy)
            .precise(true)
            .phase(phase)
            .momentum(momentum)
            .cancelled(cancelled)
            .time(Some(t)),
    );
    rt.frame(FRAME);
}

fn apply(rt: &mut Rt, t: &mut Track, action: Action, bug: Option<&str>) -> Result<(), String> {
    match action {
        Action::SubpixelCrawl { down, steps } => {
            let (x, yy) = middle(rt)?;
            // If zoomed out into a non-scrolling grid, return to 100% column so crawl is measurable.
            if bottom(rt) < 60.0 {
                rt.state.set_zoom(1.0, None);
                rt.invalidate();
                rt.frame(FRAME);
            }
            // Move away from the target edge first if already pinned there so crawl distance is measurable.
            let max = bottom(rt);
            if down && y(rt) >= max - 20.0 {
                rt.state.go_to_page(0, None);
                rt.invalidate();
                rt.frame(FRAME);
            } else if !down && y(rt) <= 20.0 {
                rt.state.go_to_page(2, None);
                rt.invalidate();
                rt.frame(FRAME);
            }
            let step = if down { 0.35_f32 } else { -0.35_f32 };
            let (start, remaining) = if bug == Some(BUG_DROPS_SUBPIXEL) {
                if let Some(tab) = rt.state.tab_mut() {
                    tab.view.stop_scroll_motion();
                }
                (y(rt), steps)
            } else {
                // First Began frame steps any prior coast in poll before on_wheel catches it.
                send_wheel(rt, x, yy, -step, GesturePhase::Began, false, false);
                ended(rt, t, "sub-pixel crawl Began")?;
                (y(rt), steps.saturating_sub(1))
            };
            t.coast_dir = 0;
            t.coast_frames = 0;
            let want = (start + step * f32::from(remaining)).clamp(0.0, bottom(rt));
            for _ in 0..remaining {
                if bug == Some(BUG_DROPS_SUBPIXEL) {
                    rt.state.pan(0.0, step);
                    rt.frame(FRAME);
                } else {
                    send_wheel(rt, x, yy, -step, GesturePhase::Moved, false, false);
                }
            }
            if bug != Some(BUG_DROPS_SUBPIXEL) {
                send_wheel(rt, x, yy, 0.0, GesturePhase::Ended, false, false);
            }
            let after = y(rt);
            if (after - want).abs() > 1.5 {
                return Err(format!("sub-pixel crawl of {remaining} x {step} from {start} expected ~{want}, got {after}"));
            }
            // Slow crawl (~21 pt/s < MIN_COAST_VELOCITY 40 pt/s) must not coast.
            ended(rt, t, "a slow sub-pixel crawl")?;
        }
        Action::Flick { down, delta } => {
            let (x, yy) = middle(rt)?;
            // If zoomed out into a non-scrolling grid, return to 100% column so coasting has room.
            if bottom(rt) < 500.0 {
                rt.state.set_zoom(1.0, None);
                rt.invalidate();
                rt.frame(FRAME);
            }
            let max = bottom(rt);
            // Leave room to flick so we actually test coasting rather than clamping at an edge.
            if down && y(rt) > max - 400.0 {
                rt.state.go_to_page(0, None);
                rt.invalidate();
                rt.frame(FRAME);
            } else if !down && y(rt) < 400.0 {
                rt.state.go_to_page(3, None);
                rt.invalidate();
                rt.frame(FRAME);
            }
            let synced = off_sync(rt);
            let dy = if down { -f32::from(delta) } else { f32::from(delta) };
            send_wheel(rt, x, yy, dy, GesturePhase::Began, false, false);
            send_wheel(rt, x, yy, dy, GesturePhase::Moved, false, false);
            send_wheel(rt, x, yy, dy, GesturePhase::Moved, false, false);
            let cancel = bug == Some(BUG_NO_COAST);
            send_wheel(rt, x, yy, 0.0, GesturePhase::Ended, false, cancel);
            followed(rt, synced)?;
            let expect_coast = View::synth_trackpad_momentum() && !t.reduced;
            if expect_coast {
                if !coasting(rt) {
                    return Err(format!("expected Linux touchpad flick (delta={delta}, down={down}) to start coasting"));
                }
                let at_lift = y(rt);
                t.coast_dir = if down { 1 } else { -1 };
                t.coast_frames = 0;
                // First coast frame must actually move in the flick direction.
                step_frame(rt, t)?;
                let after_first = y(rt);
                if (down && after_first <= at_lift) || (!down && after_first >= at_lift) {
                    return Err(format!("touchpad coast did not advance on first frame (at_lift={at_lift}, after={after_first})"));
                }
            } else {
                ended(rt, t, "a flick under Reduce Motion or non-Linux target")?;
            }
        }
        Action::Frames { n } => {
            for _ in 0..n {
                step_frame(rt, t)?;
            }
        }
        Action::TouchCatch => {
            let (x, yy) = middle(rt)?;
            send_wheel(rt, x, yy, 0.0, GesturePhase::Began, false, false);
            ended(rt, t, "touch catch (Began)")?;
            send_wheel(rt, x, yy, 0.0, GesturePhase::Ended, false, false);
            ended(rt, t, "touch catch release")?;
        }
        Action::HoldStop { down } => {
            let (x, yy) = middle(rt)?;
            let dy = if down { -28.0 } else { 28.0 };
            send_wheel(rt, x, yy, dy, GesturePhase::Began, false, false);
            send_wheel(rt, x, yy, dy, GesturePhase::Moved, false, false);
            // Hold still > FLING_HOLD (0.10 s) before lifting.
            for _ in 0..8 {
                rt.frame(FRAME);
            }
            send_wheel(rt, x, yy, 0.0, GesturePhase::Ended, false, false);
            ended(rt, t, "holding fingers still before lifting")?;
        }
        Action::NativeMomentum { down } => {
            let (x, yy) = middle(rt)?;
            let dy = if down { -24.0 } else { 24.0 };
            send_wheel(rt, x, yy, dy, GesturePhase::Began, false, false);
            send_wheel(rt, x, yy, dy, GesturePhase::Moved, false, false);
            send_wheel(rt, x, yy, dy * 0.8, GesturePhase::Moved, true, false);
            send_wheel(rt, x, yy, 0.0, GesturePhase::Ended, true, false);
            ended(rt, t, "native OS momentum")?;
        }
        Action::Jump { page } => {
            rt.state.go_to_page(usize::from(page), None);
            rt.invalidate();
            ended(rt, t, "a page jump")?;
        }
        Action::Zoom { up } => {
            let laid = rt.state.tab().map_or([0.0; 2], |tab| [tab.view.layout.width, tab.view.layout.height]);
            rt.key(KeyEvent { key: Key::Text(if up { "+" } else { "-" }.into()), mods: primary_mod() });
            rt.frame(FRAME);
            let now_laid = rt.state.tab().map_or([0.0; 2], |tab| [tab.view.layout.width, tab.view.layout.height]);
            if now_laid != laid {
                ended(rt, t, "a zoom")?;
            }
        }
        Action::Press => {
            let (_, yy) = middle(rt)?;
            let x = rt.presented("canvas").ok_or("no canvas")?.0[0] + 2.0;
            rt.pointer_move(x, yy);
            rt.pointer_down(x, yy);
            rt.frame(FRAME);
            ended(rt, t, "a pointer press")?;
            rt.cancel_pointer();
            step_frame(rt, t)?;
        }
        Action::Reduce { on } => {
            rt.set_system_reduced_motion(on);
            rt.invalidate();
            rt.frame(FRAME);
            if rt.state.reduced_motion.get() != on {
                return Err(format!("the app did not see Reduce Motion turn {}", if on { "on" } else { "off" }));
            }
            t.reduced = on;
            if on {
                // `reduced_motion` updates inside `view()` (after that frame's `poll`); the next
                // frame's `settle` must stop any active coast before advancing a single pixel.
                let at = y(rt);
                rt.frame(FRAME);
                ended(rt, t, "turning Reduce Motion on")?;
                if (y(rt) - at).abs() > 0.5 {
                    return Err(format!("touchpad coast advanced from {at} to {} after Reduce Motion turned on", y(rt)));
                }
            }
        }
        Action::Split => {
            while t.coast_dir != 0 {
                step_frame(rt, t)?;
            }
            split::separate(&mut rt.state);
            split::toggle(&mut rt.state);
            split::pick_this(&mut rt.state);
            if !split::synced(&rt.state) {
                split::toggle_sync(&mut rt.state);
            }
            settle(rt);
            if !split::synced(&rt.state) {
                return Err("the split did not sync".into());
            }
        }
    }
    Ok(())
}

impl Host for LinuxTouchpadScroll {
    type App = Touchpad;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Touchpad, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        write_fixtures(&dir)?;
        let app = Desktop::start(dir.clone())?;
        app.run(move |rt| {
            // Match rune-host's native Linux/BSD configuration (typed.rs:197) so WheelLock treats
            // consecutive Began events within 50 ms as new finger swipes, not macOS OS momentum.
            rt.set_trackpad_momentum(View::synth_trackpad_momentum());
            rt.state.open_path(dir.join(name(MULTI)));
            settle(rt);
            finish_tiles(&mut rt.state)?;
            settle(rt);
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Touchpad { app, track: Arc::default() })
    }

    fn act(&self, app: &mut Touchpad, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let track = app.track.clone();
        app.app
            .run(move |rt| {
                let mut t = track.lock().map_err(|_| "the track is poisoned".to_string())?;
                apply(rt, &mut t, action, bug.as_deref())?;
                Ok(snap(rt))
            })
            .map(drop)
            .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for LinuxTouchpadScroll {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Linux/BSD touchpad scrolling accumulates sub-pixel deltas without stalling, coasts smoothly after lift, respects Reduce Motion and hold/cancel/native-momentum rules, stops on touch/press/jump/zoom, and keeps synced split panes aligned".into()),
            max_steps: Some(24),
            bug: Some(BUG_NO_COAST.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, LinuxTouchpadScroll)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        let mut c = Vec::new();
        for down in [true, false] {
            c.push(Choice::exact(Flick { down, delta: 24 }).weight(8));
            c.push(Choice::exact(Flick { down, delta: 40 }).weight(4));
            c.push(Choice::exact(SubpixelCrawl { down, steps: 24 }).weight(5));
            c.push(Choice::exact(HoldStop { down }).weight(2));
            c.push(Choice::exact(NativeMomentum { down }).weight(2));
            c.push(Choice::exact(Zoom { up: down }).weight(1));
            c.push(Choice::exact(Reduce { on: down }).weight(1));
        }
        for n in [1, 4, 12, 30] {
            c.push(Choice::exact(Frames { n }).weight(5));
        }
        c.push(Choice::exact(TouchCatch).weight(3));
        c.push(Choice::exact(Press).weight(2));
        c.push(Choice::exact(Jump { page: 2 }).weight(2));
        c.push(Choice::exact(Split).weight(1));
        c
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}