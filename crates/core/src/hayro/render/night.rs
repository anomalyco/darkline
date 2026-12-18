//! Applied once, before a paint reaches either the CPU canvas or a recorded GPU scene.
use crate::PageTheme;
use hayro_interpret::{ImageData, LumaData};
use vello_cpu::color::{AlphaColor, LinearSrgb, Oklab, Srgb};

impl PageTheme {
    /// Map a straight-alpha sRGB paint, including text drawn by the viewer over an edited page.
    pub fn ink(self, rgba: [u8; 4], text: bool) -> [u8; 4] {
        self.paint(rgba, text, false)
    }

    pub(super) fn paint(self, rgba: [u8; 4], text: bool, highlight: bool) -> [u8; 4] {
        if self == Self::Original {
            return rgba;
        }
        let [r, g, b, a] = rgba;
        if r == g && g == b {
            return neutral(r, a);
        }
        night(AlphaColor::from_rgba8(r, g, b, a), text, highlight).to_rgba8().to_u8_array()
    }

    pub(super) fn shade(self, rgba: [f32; 4]) -> AlphaColor<Srgb> {
        let color = AlphaColor::new(rgba);
        if self == Self::Original { color } else { night(color, false, false) }
    }
}

// A soft neutral ramp with a little extra separation for midtone rules and small print.
fn neutral(gray: u8, alpha: u8) -> [u8; 4] {
    let g = u32::from(gray);
    let y = 216 - ((g * (765 + g) * 192 + 130050) / 260100) as u8;
    [y, y, y + 2, alpha]
}

fn night(color: AlphaColor<Srgb>, text: bool, highlight: bool) -> AlphaColor<Srgb> {
    let [r, g, blue, alpha] = color.components;
    let spread = r.max(g).max(blue) - r.min(g).min(blue);
    let [l, a, b, _] = color.convert::<Oklab>().components;
    // Near neutrals follow the same ramp as black type and white paper. Reflect lightness
    // on the neutral axis; retain more of the original lightness of saturated chart colours
    // so the bright end of a colour scale still stands out. Highlights need room for ink.
    let accent = (spread * 2.5).min(1.0);
    let gray = ((r * 0.213 + g * 0.715 + blue * 0.072) * 255.0).round() as u8;
    let [nr, ng, nb, _] = neutral(gray, 255);
    let base = AlphaColor::<Srgb>::from_rgba8(nr, ng, nb, 255).convert::<Oklab>().components[0];
    let vivid = if highlight { 0.43 } else if text { 0.76 } else { (0.93 - l * 0.72).max(l * 0.91).max(0.59) };
    let target = base + (vivid - base) * accent;
    // Reducing both chromatic axes together keeps the hue. Clipping RGB instead shifts
    // saturated blues to purple and makes distinct chart series look the same.
    let at = |c| AlphaColor::<Oklab>::new([target, a * c, b * c, alpha]).convert::<LinearSrgb>();
    let mut high = 1.0;
    let mut low = 0.0;
    let mut c = high;
    for _ in 0..7 {
        let rgb = at(c);
        if rgb.components[..3].iter().all(|x| (0.0..=1.0).contains(x)) {
            if c == 1.0 {
                return rgb.convert();
            }
            low = c;
        } else {
            high = c;
        }
        c = (low + high) * 0.5;
    }
    at(low).convert()
}

/// Decide on the whole decoded source, before tile clipping, alpha premultiplication or
/// image resampling. Colour spaces (including ICC and CMYK) have already become RGB or gray.
pub(super) fn adapt(image: &mut ImageData, alpha: Option<&LumaData>, fraction: f64) {
    if fraction < 0.35 && alpha.is_none() {
        return;
    }
    let (w, h) = match image {
        ImageData::Luma(i) => (i.width as usize, i.height as usize),
        ImageData::Rgb(i) => (i.width as usize, i.height as usize),
    };
    if w == 0 || h == 0 || alpha.is_some_and(|m| m.width == 0 || m.height == 0) {
        return;
    }
    let mut visible = 0;
    let mut transparent = false;
    let mut coloured = 0;
    let mut paper = 0;
    let mut dark = 0;
    // Stratify the samples: a regular stride along a text scan can land between every line.
    let mut seed = 17u32;
    let count = (w * h).min(4096);
    for n in 0..count {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let i = ((n as u64 * 65536 + (seed >> 16) as u64) * (w * h) as u64 / (count as u64 * 65536)) as usize;
        if let Some(mask) = alpha {
            let x = ((i % w) as u64 * u64::from(mask.width) / w as u64) as usize;
            let y = ((i / w) as u64 * u64::from(mask.height) / h as u64) as usize;
            let opacity = mask.data[y * mask.width as usize + x];
            transparent |= opacity < 240;
            if opacity < 12 {
                continue;
            }
        }
        let y = match image {
            ImageData::Luma(gray) => gray.data[i],
            ImageData::Rgb(rgb) => {
                let [r, g, b] = rgb.data.as_chunks::<3>().0[i];
                coloured += i32::from(r.max(g).max(b) - r.min(g).min(b) > 26);
                g
            }
        };
        visible += 1;
        paper += i32::from(y >= 209);
        dark += i32::from(y <= 80);
    }
    // A continuous-tone monochrome photo is not a scan. Require a dominant paper peak
    // and few midtones, or transparent, predominantly dark line work.
    let scan = fraction >= 0.35 && paper * 100 >= visible * 56 && (paper + dark) * 100 >= visible * 78;
    let drawing = transparent && dark * 100 >= visible * 80;
    if coloured * 100 > visible || (!scan && !drawing) {
        return;
    }
    // Scanner shadows and off-white stock shouldn't turn into luminous borders.
    // The small table also keeps the per-sample work independent of colour-space math.
    let ramp: [[u8; 4]; 256] = std::array::from_fn(|i| {
        let value = if scan { (i.saturating_sub(16) * 255 / 206).min(255) } else { i };
        neutral(value as u8, 255)
    });
    match image {
        ImageData::Luma(gray) => {
            for p in &mut gray.data {
                *p = ramp[*p as usize][0];
            }
        }
        ImageData::Rgb(rgb) => {
            for [r, g, b] in rgb.data.as_chunks_mut::<3>().0 {
                if (*r).max(*g).max(*b) - (*r).min(*g).min(*b) <= 26 {
                    [*r, *g, *b, _] = ramp[*g as usize];
                }
            }
        }
    }
}
