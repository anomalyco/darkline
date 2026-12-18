//! Time-stamped pen paths shared by the software rasterizer and GPU renderer.
//! Coordinates are in the signing pad's 448 × 160 points, independent of export DPI.

mod cpu;
mod effects;
mod handwriting;

pub use cpu::raster;
pub use handwriting::supported;

/// Original font notices for redistributing the derived pressure paths.
pub const FACE_LICENCES: &[(&str, &str)] = &[
    ("Kaushan Script", include_str!("../faces/rush-OFL.txt")),
    ("Dancing Script", include_str!("../faces/loop-OFL.txt")),
    (
        "Architects Daughter",
        include_str!("../faces/draft-OFL.txt"),
    ),
    ("Caveat", include_str!("../faces/note-OFL.txt")),
    ("Playball", include_str!("../faces/flourish-OFL.txt")),
];

pub const SETTLE: f32 = 1.6;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum Style {
    #[default]
    Slash,
    Cursive,
    Print,
    Loose,
    Vintage,
}

impl Style {
    pub const ALL: [Self; 5] = [
        Self::Slash,
        Self::Cursive,
        Self::Print,
        Self::Loose,
        Self::Vintage,
    ];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Material {
    Blood,
    Watercolor,
    Fountain,
    Ballpoint,
}

impl Material {
    pub const ALL: [Self; 4] = [
        Self::Blood,
        Self::Watercolor,
        Self::Fountain,
        Self::Ballpoint,
    ];
}

#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub time: f32,
}

pub type Stroke = Vec<Point>;

#[derive(Clone, Debug, Default)]
pub struct Drawing {
    pub strokes: Vec<Stroke>,
    /// Last contact with the paper, excluding the time the ink takes to settle.
    pub duration: f32,
}

/// Each end packs its centre, radius and wetness into a single vertex attribute.
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Segment {
    pub a: [f32; 4],
    pub b: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct Frame {
    /// Salt for paper grain and local liquid breakup. Never a frame counter.
    pub seed: u32,
    pub segments: Vec<Segment>,
    pub material: Material,
    /// Straight sRGB.
    pub color: [f32; 3],
}

pub fn typed(text: &str, style: Style) -> Drawing {
    handwriting::write(text, style)
}

/// Round off the corners between pointer samples with midpoint quadratic arcs.
/// Fast sweeps leave a fine trail; a change of direction loads the nib.
pub fn drawn(strokes: &[Vec<[f32; 2]>]) -> Drawing {
    let mut result = Drawing::default();
    let mut time = 0.0;
    for stroke in strokes {
        let mut samples = stroke
            .iter()
            .copied()
            .filter(|p| p.iter().all(|v| v.is_finite()))
            .peekable();
        let Some(mut start) = samples.next() else {
            continue;
        };
        let mut radius = 3.2;
        let mut path = vec![Point {
            x: start[0],
            y: start[1],
            radius,
            time,
        }];
        while let Some(control) = samples.next() {
            let end = samples.peek().map_or(control, |next| {
                [(control[0] + next[0]) * 0.5, (control[1] + next[1]) * 0.5]
            });
            let span = (end[0] - start[0]).hypot(end[1] - start[1]);
            let target = 1.25 + 3.25 / (1.0 + span * 0.11);
            let steps = (span / 2.0).ceil().clamp(1.0, 64.0) as usize;
            let from = radius;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let u = 1.0 - t;
                let axis = |j: usize| u * u * start[j] + 2.0 * u * t * control[j] + t * t * end[j];
                time += span / (steps as f32 * 450.0);
                radius = from + (target - from) * t * 0.6;
                path.push(Point {
                    x: axis(0),
                    y: axis(1),
                    radius,
                    time,
                });
            }
            start = end;
        }
        result.strokes.push(path);
        result.duration = time;
        time += 0.07;
    }
    result
}

impl Drawing {
    /// Clip at the moving nib rather than revealing entire sampled segments at once.
    /// The same function at duration + SETTLE is the immutable export.
    pub fn frame(&self, material: Material, color: [f32; 3], time: f32) -> Frame {
        let time = time.clamp(0.0, self.duration + SETTLE);
        // A ball rolls a much more even track than a soft nib. Keep its
        // hairlines printable rather than scaling every stroke to a thread.
        let (gain, tip) = match material {
            Material::Blood => (0.98, 0.14),
            Material::Watercolor => (0.73, 0.08),
            Material::Fountain => (0.52, 0.36),
            Material::Ballpoint => (0.165, 0.60),
        };
        let pack = |p: Point| {
            [
                p.x,
                p.y,
                p.radius * gain + tip,
                (1.0 - (time - p.time) / SETTLE).clamp(0.0, 1.0),
            ]
        };
        let mut segments = Vec::new();
        for stroke in &self.strokes {
            let Some(&first) = stroke.first() else {
                continue;
            };
            if first.time > time {
                continue;
            }
            let mut a = pack(first);
            if stroke.len() == 1 {
                segments.push(Segment { a, b: a });
            }
            for pair in stroke.windows(2) {
                let [prev, next] = [pair[0], pair[1]];
                let mut b = pack(next);
                if next.time > time {
                    let t = (time - prev.time) / (next.time - prev.time);
                    for i in 0..3 {
                        b[i] = a[i] + t * (b[i] - a[i]);
                    }
                    segments.push(Segment { a, b });
                    break;
                }
                segments.push(Segment { a, b });
                a = b;
            }
        }
        // A take is identified by its first pen contact, independent of its
        // pigment, output resolution, replay clock or later strokes.
        let seed = self.strokes.first().and_then(|s| s.first()).map_or(0, |p| {
            ((p.x * 16.).round() as u32).wrapping_mul(0x9e37_79b9)
                ^ ((p.y * 16.).round() as u32).wrapping_mul(0x85eb_ca6b)
        });
        if material == Material::Blood {
            effects::liquid(self, seed, time, &mut segments);
        }
        Frame {
            seed,
            segments,
            material,
            color,
        }
    }
}
