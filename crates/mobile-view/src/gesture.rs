//! Each contact is claimed by one gesture. Only a stationary hold can begin a selection;
//! crossing the drag threshold cancels that possibility for the lifetime of the contact.
use super::*;
use reader_core::TextPos;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Start,
    Move,
    End,
    Cancel,
}

const SLOP: f32 = 8.;
const HOLD: f64 = 0.40;
const DOUBLE_TAP: f64 = 0.35;
// ln(0.998) per millisecond, expressed in seconds on Rune's clock.
const FRICTION: f32 = 2.002_002_7;
const SAMPLE_WINDOW: f64 = 0.096;
const STOP: f32 = 18.;

#[derive(Default)]
struct Motion(std::collections::VecDeque<(f64, Point)>);

impl Motion {
    fn sample(&mut self, now: f64, at: Point) {
        while self.0.front().is_some_and(|(t, _)| now - t > SAMPLE_WINDOW) || self.0.len() >= 32 {
            self.0.pop_front();
        }
        // Coalesced moves can have the same timestamp. Keep their total displacement.
        if let Some((t, p)) = self.0.back_mut()
            && now <= *t
        {
            *p = at;
        } else {
            self.0.push_back((now, at));
        }
    }

    fn release(&self, now: f64, at: Point) -> [f32; 2] {
        // A duplicate last move must neither erase a flick nor revive one after a pause.
        let Some(&(last, _)) = self.0.back() else { return [0.; 2] };
        let Some(&(first, from)) = self.0.iter().find(|(t, _)| now - t <= SAMPLE_WINDOW) else { return [0.; 2] };
        let dt = (now - first) as f32;
        let paused = self.0.iter().rev().take_while(|(_, p)| distance(*p, at) < 2.).any(|(t, _)| now - t > 0.06);
        if paused || now - last > 0.06 || dt < 0.012 || distance(from, at) < 4. {
            return [0.; 2];
        }
        // Estimate the slope of the whole recent motion. A lift often reports
        // the same position twice, or a few points back in the opposite
        // direction; it should not be the endpoint of a two-sample derivative.
        let mut n = 0.;
        let (mut sum, mut sq, mut pos, mut cross) = (0., 0., [0.; 2], [0.; 2]);
        for &(time, p) in self.0.iter().filter(|(t, _)| *t >= first) {
            let t = (time - first) as f32;
            n += 1.;
            sum += t;
            sq += t * t;
            for (i, d) in [from.x - p.x, from.y - p.y].into_iter().enumerate() {
                pos[i] += d;
                cross[i] += d * t;
            }
        }
        let denom = n * sq - sum * sum;
        let velocity = if n >= 3. && denom > 0.000_01 {
            std::array::from_fn(|i| (n * cross[i] - sum * pos[i]) / denom)
        } else {
            [(from.x - at.x) / dt, (from.y - at.y) / dt]
        };
        let speed = velocity[0].hypot(velocity[1]);
        if speed < 160. {
            return [0.; 2];
        }
        velocity.map(|v| v * (6000. / speed).min(1.))
    }
}

#[derive(Clone, Copy, Default)]
enum Mode {
    #[default]
    Idle,
    Pending,
    Brake,
    Pan,
    Pinch {
        second: u64,
        at: Point,
    },
    Held,
    Handle {
        fixed: TextPos,
        offset: Point,
    },
    /// A text tool's drag has begun selecting; the selection is the live preview.
    Marking,
    Tool {
        moved: bool,
    },
    Ink,
}
#[derive(Default)]
pub(super) struct Gesture {
    mode: Mode,
    id: u64,
    origin: Point,
    last: Point,
    down: f64,
    time: f64,
    motion: Motion,
    velocity: [f32; 2],
    tap: Option<(f64, Point, bool)>,
}

impl Gesture {
    pub(super) fn panning(&self) -> bool {
        matches!(self.mode, Mode::Pan)
    }

    pub(super) fn active(&self) -> bool {
        !self.at_rest()
    }

    pub(super) fn moving_start(&self, selection: Selection) -> bool {
        match self.mode {
            Mode::Handle { fixed, .. } => selection.range().1 == fixed,
            _ => selection.focus < selection.anchor_start,
        }
    }

    pub(super) fn lens(&self) -> Option<Point> {
        match self.mode {
            Mode::Handle { .. } => Some(self.last),
            Mode::Held if self.last != self.origin => Some(self.last),
            _ => None,
        }
    }

    pub(super) fn at_rest(&self) -> bool {
        matches!(self.mode, Mode::Idle) && self.velocity == [0.; 2]
    }
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}
fn middle(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}
fn selects_text(tool: Option<Tool>) -> bool {
    matches!(tool, Some(Tool::Highlight | Tool::Underline | Tool::Strikeout | Tool::Redact | Tool::EditText))
}
fn is_tool(tool: Option<Tool>) -> bool {
    tool.is_some_and(|t| !matches!(t, Tool::Ink | Tool::Signature))
}

impl MobileView {
    /// Whether a markup or text tool is dragging a live selection preview: hosts hide the
    /// selection bar and handles and draw the preview in the tool's colour while this is true.
    pub(crate) fn marking(&self) -> bool {
        matches!(self.gesture.mode, Mode::Marking)
    }

    /// Coordinates are local to the surface, times in seconds on the host's steady clock.
    pub fn touch(&mut self, phase: Phase, id: u64, at: Point, now: f64) {
        if self.layout.is_empty() || !at.x.is_finite() || !at.y.is_finite() || !now.is_finite() {
            return;
        }
        if phase == Phase::Start {
            match self.gesture.mode {
                Mode::Idle => {
                    let pending = self.sign.pending.is_some();
                    let mode = if self.gesture.active() {
                        Mode::Brake
                    } else if let Some((fixed, offset)) = self.handle_at(at) {
                        Mode::Handle { fixed, offset }
                    } else if !pending && matches!(self.tool, Some(Tool::Ink | Tool::Signature)) {
                        self.target = self.anchor(at);
                        self.stroke.clear();
                        self.stroke.push(self.target.1);
                        Mode::Ink
                    } else if !pending && is_tool(self.tool) {
                        Mode::Tool { moved: false }
                    } else {
                        Mode::Pending
                    };
                    let tap = if self.tool.is_some() || self.gesture.active() { None } else { self.gesture.tap };
                    self.gesture = Gesture { mode, id, origin: at, last: at, down: now, time: now, tap, ..Default::default() };
                    self.gesture.motion.sample(now, at);
                }
                Mode::Pinch { .. } => {}
                old if id != self.gesture.id => {
                    // A second finger takes over into a pinch and cancels the one-finger tool
                    // action: no partial stroke, no preview selection and no placement tap.
                    if matches!(old, Mode::Ink) {
                        self.stroke.clear();
                    }
                    if matches!(old, Mode::Marking) {
                        self.selection = None;
                    }
                    self.gesture.mode = Mode::Pinch { second: id, at };
                    self.gesture.tap = None;
                    self.gesture.velocity = [0.; 2];
                }
                _ => {}
            }
            return;
        }
        let g = &mut self.gesture;
        if matches!(g.mode, Mode::Idle) || (id != g.id && !matches!(g.mode, Mode::Pinch { second, .. } if second == id)) {
            return;
        }
        if phase == Phase::Cancel {
            let mode = g.mode;
            self.gesture = Gesture::default();
            self.stroke.clear();
            if matches!(mode, Mode::Marking) {
                self.selection = None;
            }
            return;
        }
        if let Mode::Pinch { second, at: other } = g.mode {
            if phase == Phase::End {
                // A remaining finger may continue panning but cannot turn into a tap or hold.
                if id == g.id {
                    g.id = second;
                    g.last = other;
                }
                g.mode = Mode::Pan;
                g.motion = Motion::default();
                g.motion.sample(now, g.last);
                g.time = now;
            } else {
                let fixed = if id == g.id { other } else { g.last };
                let old = if id == g.id { g.last } else { other };
                let before = middle(old, fixed);
                let after = middle(at, fixed);
                if id == g.id {
                    g.last = at;
                } else {
                    g.mode = Mode::Pinch { second, at };
                }
                let span = distance(old, fixed);
                if span >= 1. {
                    self.zoom_at(distance(at, fixed) / span, before);
                }
                self.pan(before.x - after.x, before.y - after.y);
            }
            return;
        }
        let mut previous = g.last;
        if matches!(g.mode, Mode::Pending | Mode::Brake) && distance(g.origin, at) > SLOP {
            g.mode = Mode::Pan;
            g.tap = None;
            previous = g.origin;
        }
        if phase == Phase::Move && matches!(g.mode, Mode::Pending | Mode::Brake | Mode::Pan) {
            g.motion.sample(now, at);
        }
        g.last = at;
        g.time = now;
        let mode = g.mode;
        if phase == Phase::End {
            g.mode = Mode::Idle;
        }
        match mode {
            Mode::Pending if phase == Phase::End => {
                if now - g.down >= HOLD && self.sign.pending.is_none() {
                    self.select_word(at);
                } else if let Some((then, first, chrome)) = g.tap.take()
                    && now - then <= DOUBLE_TAP
                    && distance(first, at) <= 2. * SLOP
                {
                    self.chrome = chrome;
                    self.double_tap(at);
                } else {
                    g.tap = Some((now, at, self.chrome));
                    self.tap(at);
                }
            }
            Mode::Pan => {
                let (dx, dy) = (previous.x - at.x, previous.y - at.y);
                if phase == Phase::End {
                    g.velocity = g.motion.release(now, at);
                }
                self.pan(dx, dy);
            }
            Mode::Held => self.extend_selection(at),
            Mode::Handle { fixed, offset } => self.drag_handle(fixed, Point::new(at.x + offset.x, at.y + offset.y)),
            Mode::Tool { moved } => {
                let far = !moved && distance(g.origin, at) > SLOP;
                if far && selects_text(self.tool) {
                    let origin = g.origin;
                    if phase == Phase::End {
                        self.select_word(origin);
                        self.extend_selection(at);
                        self.finish_selection_tool();
                    } else {
                        g.mode = Mode::Marking;
                        self.select_word(origin);
                        self.extend_selection(at);
                    }
                } else if far {
                    if phase != Phase::End {
                        g.mode = Mode::Tool { moved: true };
                    }
                } else if phase == Phase::End && !moved {
                    self.tap(at);
                }
            }
            Mode::Marking => {
                self.extend_selection(at);
                if phase == Phase::End {
                    self.finish_selection_tool();
                }
            }
            Mode::Ink => {
                let (page, p) = self.anchor(at);
                if page == self.target.0 && self.stroke.last().is_none_or(|last| distance(*last, p) > 0.05) {
                    self.stroke.push(p);
                }
                if phase == Phase::End {
                    if self.stroke.len() > 1
                        && let Err(e) = self.ink()
                    {
                        self.report(e);
                    }
                    self.stroke.clear();
                }
            }
            _ => {}
        }
    }
    pub(super) fn animate(&mut self, now: f64) -> bool {
        let g = &mut self.gesture;
        if matches!(g.mode, Mode::Pending) {
            if now - g.down >= HOLD && self.sign.pending.is_none() {
                g.mode = Mode::Held;
                let at = g.last;
                self.select_word(at);
            }
            return true;
        }
        let [vx, vy] = g.velocity;
        if !matches!(g.mode, Mode::Idle) || g.velocity == [0.; 2] {
            return false;
        }
        let dt = (now - g.time).max(0.) as f32;
        if dt == 0. {
            return true;
        }
        g.time = now;
        let before = self.scroll;
        // Exact exponential integration keeps the same travel at 60 and 120 Hz.
        // If the coast would pass an edge, shorten its stopping distance to
        // that edge without an abrupt velocity change or a rubber-band bounce.
        let mut approaching_edge = false;
        for (i, (speed, len)) in [(vx, self.layout.width), (vy, self.layout.height)].into_iter().enumerate() {
            let end = if speed > 0. { (len - self.viewport[i]).max(0.) } else { 0. };
            let room = (end - before[i]).abs();
            if room == 0. || speed == 0. {
                g.velocity[i] = 0.;
                continue;
            }
            let rate = FRICTION.max(speed.abs() / room);
            let fraction = -(-rate * dt).exp_m1();
            let travel = (speed.abs() / rate * fraction).min(room);
            self.scroll[i] = before[i] + travel.copysign(speed);
            g.velocity[i] = speed * (1. - fraction);
            if rate > FRICTION && room - travel <= 0.5 / self.scale {
                self.scroll[i] = end;
                g.velocity[i] = 0.;
            } else if self.scroll[i] == before[i] || travel == room {
                g.velocity[i] = 0.;
            } else if rate > FRICTION {
                approaching_edge = true;
            }
        }
        if !approaching_edge && g.velocity[0].hypot(g.velocity[1]) < STOP {
            self.gesture.velocity = [0.; 2];
        }
        self.position_pages();
        self.scroll != before
    }
}
