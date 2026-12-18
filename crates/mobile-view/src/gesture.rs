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
const FRICTION: f32 = 5.;

#[derive(Clone, Copy, Default)]
enum Mode {
    #[default]
    Idle,
    Pending,
    Pan,
    Pinch {
        second: u64,
        at: Point,
    },
    Held,
    Handle(TextPos),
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
    velocity: [f32; 2],
    tap: Option<(f64, Point, bool)>,
}

impl Gesture {
    pub(super) fn at_rest(&self) -> bool {
        matches!(self.mode, Mode::Idle)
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
                    let mode = if let Some(start) = self.handle_at(at) {
                        self.handle_fixed(start).map_or(Mode::Tool { moved: false }, Mode::Handle)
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
                    let tap = if self.tool.is_some() { None } else { self.gesture.tap };
                    self.gesture = Gesture { mode, id, origin: at, last: at, down: now, time: now, tap, ..Default::default() };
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
        if matches!(g.mode, Mode::Pending) && distance(g.origin, at) > SLOP {
            g.mode = Mode::Pan;
            g.tap = None;
            previous = g.origin;
        }
        let elapsed = now - g.time;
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
                if phase == Phase::Move {
                    let dt = (elapsed as f32).max(0.008);
                    g.velocity = [(dx / dt).clamp(-6000., 6000.), (dy / dt).clamp(-6000., 6000.)];
                } else if elapsed > 0.12 || g.velocity[0].hypot(g.velocity[1]) < 140. {
                    g.velocity = [0.; 2];
                }
                self.pan(dx, dy);
            }
            Mode::Held => self.extend_selection(at),
            Mode::Handle(fixed) => self.drag_handle(fixed, at),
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
        if !matches!(g.mode, Mode::Idle) || vx.hypot(vy) < 18. {
            return false;
        }
        let dt = (now - g.time).clamp(0., 0.05) as f32;
        if dt == 0. {
            return true;
        }
        g.time = now;
        let decay = (-FRICTION * dt).exp();
        g.velocity = [vx * decay, vy * decay];
        let before = self.scroll;
        self.pan(vx * dt, vy * dt);
        if self.scroll == before {
            self.gesture.velocity = [0.; 2];
        }
        self.scroll != before
    }
}
