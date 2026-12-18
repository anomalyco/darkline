//! A single connected autograph, following the four gestures of mrjf's
//! liquid-signature demonstration: up-and-down, cross, run, finishing flick.
//! Each curve ends at a pressure knot. Pen speed is independent of screen DPI.
use crate::{Drawing, Point, Stroke};

type Knot = (f32, f32, f32);
struct Pen {
    drawing: Drawing,
    nib: Knot,
    line: Stroke,
}
impl Pen {
    fn lift(&mut self, p: Knot) {
        if !self.line.is_empty() {
            self.drawing.strokes.push(std::mem::take(&mut self.line));
            self.drawing.duration += 0.082;
        }
        self.nib = p;
        self.line.push(Point {
            x: p.0,
            y: p.1,
            radius: p.2,
            time: self.drawing.duration,
        });
    }

    fn sweep(&mut self, a: [f32; 2], b: [f32; 2], end: Knot, ms: f32) {
        let start = self.nib;
        let n = (ms / 7.0).ceil() as usize;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1. - t;
            let cubic = |p: f32, c: f32, d: f32, q: f32| {
                u * u * u * p + 3. * u * t * (u * c + t * d) + t * t * t * q
            };
            let x = cubic(start.0, a[0], b[0], end.0);
            let y = cubic(start.1, a[1], b[1], end.1);
            let pressure = start.2 + (end.2 - start.2) * t * t * (3. - 2. * t);
            self.line.push(Point {
                x: x + 0.37 * (y * 0.26 + x * 0.08).sin(),
                y: y + 0.33 * (x * 0.19 - y * 0.21).sin(),
                radius: pressure * (1. + 0.033 * (x * 0.16 + y * 0.35).sin()),
                time: self.drawing.duration + ms * 0.00079 * t,
            });
        }
        self.drawing.duration += ms * 0.00079;
        self.nib = end;
    }
}

pub(super) fn prefix(text: &str) -> Option<Drawing> {
    if text == "a" || !text.is_ascii() || !"anomaly".starts_with(&text.to_ascii_lowercase()) {
        return None;
    }
    let mut pen = Pen {
        drawing: Drawing::default(),
        nib: (0., 0., 0.),
        line: Vec::new(),
    };
    let n = text.len();
    pen.lift((44., 126., 6.0));
    pen.sweep([43., 116.], [58., 94.], (80., 66., 2.55), 146.);
    pen.sweep([97., 43.], [120., 15.], (127., 15., 4.3), 149.);
    pen.sweep([136., 12.], [124., 37.], (119., 50., 6.4), 102.);
    pen.sweep([112., 68.], [99., 95.], (103., 106., 7.25), 140.);
    pen.lift((22., 105., 6.2));
    pen.sweep([36., 104.], [64., 87.], (84., 81., 2.5), 98.);
    pen.sweep([98., 76.], [108., 77.], (115., 79., 4.1), 50.);
    if n >= 2 {
        pen.lift((104., 105., 4.7));
        pen.sweep([110., 89.], [136., 59.], (143., 59., 4.2), 120.);
        pen.sweep([145., 63.], [125., 96.], (137., 91., 6.3), 115.);
        pen.sweep([149., 84.], [163., 52.], (176., 49., 4.4), 100.);
    }
    if n >= 3 {
        pen.sweep([163., 56.], [145., 92.], (154., 98., 6.0), 120.);
        pen.sweep([165., 97.], [193., 63.], (187., 52., 5.25), 135.);
        pen.sweep([183., 46.], [172., 53.], (170., 59., 6.5), 64.);
        pen.sweep([182., 54.], [195., 59.], (205., 51., 3.6), 78.);
    }
    if n >= 4 {
        pen.sweep([201., 66.], [185., 94.], (186., 104., 7.25), 125.);
        pen.sweep([195., 85.], [226., 43.], (233., 40., 3.7), 136.);
        pen.sweep([233., 49.], [211., 78.], (214., 86., 5.9), 101.);
        pen.sweep([222., 74.], [238., 52.], (248., 54., 3.7), 79.);
        pen.sweep([254., 61.], [224., 96.], (238., 91., 6.1), 125.);
    }
    if n >= 5 {
        pen.sweep([251., 83.], [278., 48.], (291., 46., 3.25), 109.);
        pen.lift((291., 47., 4.1));
        pen.sweep([282., 45.], [241., 91.], (254., 92., 5.85), 146.);
        pen.sweep([264., 92.], [285., 58.], (293., 46., 3.4), 115.);
        pen.sweep([289., 60.], [266., 98.], (277., 99., 6.85), 128.);
    }
    if n >= 6 {
        pen.sweep([297., 91.], [341., 30.], (331., 28., 5.55), 174.);
        pen.sweep([325., 25.], [307., 65.], (305., 76., 6.45), 115.);
        pen.sweep([303., 82.], [300., 91.], (294., 98., 4.0), 60.);
    }
    if n >= 7 {
        pen.sweep([312., 88.], [335., 64.], (346., 49., 3.45), 123.);
        pen.sweep([345., 60.], [322., 89.], (339., 83., 6.2), 102.);
        pen.sweep([354., 78.], [369., 49.], (375., 39., 3.4), 118.);
        pen.sweep([366., 62.], [329., 113.], (314., 118., 6.85), 166.);
        pen.sweep([308., 119.], [321., 104.], (341., 91., 3.85), 93.);
        pen.sweep([369., 72.], [391., 61.], (414., 43., 2.55), 131.);
    }
    pen.drawing.strokes.push(pen.line);
    Some(pen.drawing)
}
