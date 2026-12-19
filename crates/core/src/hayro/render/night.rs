//! Applied once, before a paint reaches either the CPU canvas or a recorded GPU scene.
use crate::PageTheme;
use hayro_interpret::{ImageData, LumaData};
use std::sync::LazyLock;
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

    /// A mesh commonly repeats the same 8-bit colour across hundreds of adjacent pixels.
    /// Cache the unassociated colour, not the alpha, and keep the day path allocation-free.
    pub(super) fn texture_mapper(self) -> impl FnMut([f32; 4]) -> AlphaColor<Srgb> {
        let mut cache = (self == Self::Night).then(|| vec![None; 256]);
        move |sample| {
            let color = AlphaColor::<Srgb>::new(sample);
            let Some(table) = &mut cache else { return color };
            let [r, g, b, _] = color.to_rgba8().to_u8_array();
            let index = r.wrapping_mul(17).wrapping_add(g.wrapping_mul(5)).wrapping_add(b);
            let slot = &mut table[index as usize];
            if let Some((key, mapped)) = *slot && key == [r, g, b] {
                return AlphaColor::<Srgb>::new(mapped).with_alpha(sample[3]);
            }
            let [r1, g1, b1, _] = self.ink([r, g, b, 255], false);
            let mapped = AlphaColor::<Srgb>::from_rgba8(r1, g1, b1, 255);
            *slot = Some(([r, g, b], mapped.components));
            mapped.with_alpha(sample[3])
        }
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
    static BASE: LazyLock<[f32; 256]> = LazyLock::new(|| std::array::from_fn(|i| {
        let [r, g, b, _] = neutral(i as u8, 255);
        AlphaColor::<Srgb>::from_rgba8(r, g, b, 255).convert::<Oklab>().components[0]
    }));
    let base = BASE[gray as usize];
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

fn luma([r, g, b]: [u8; 3]) -> u8 {
    ((54 * u16::from(r) + 183 * u16::from(g) + 19 * u16::from(b) + 128) >> 8) as u8
}

fn spread([r, g, b]: [u8; 3]) -> u8 {
    r.max(g).max(b) - r.min(g).min(b)
}

/// Decide on the whole decoded source, before tile clipping, alpha premultiplication or
/// image resampling. Colour spaces (including ICC and CMYK) have already become RGB or gray.
/// Returns true for a mapped single-channel image so expansion can add the paper's blue tint.
pub(super) fn adapt(image: &mut ImageData, alpha: Option<&LumaData>, paper_sized: bool, glyph: bool) -> bool {
    if !paper_sized && !glyph && alpha.is_none() {
        return false;
    }
    let (w, h, pixels) = match image {
        ImageData::Luma(i) => (i.width, i.height, i.data.len()),
        ImageData::Rgb(i) => (i.width, i.height, i.data.len() / 3),
    };
    if pixels == 0 || u64::from(w) * u64::from(h) != pixels as u64 {
        return false;
    }
    if let Some(m) = alpha && (m.data.is_empty() || u64::from(m.width) * u64::from(m.height) != m.data.len() as u64) {
        return false;
    }
    let mut visible = 0;
    let mut transparent = false;
    let mut coloured = 0;
    let mut paper = 0;
    let mut dark = 0;
    // Stratify the samples: a regular stride along a text scan can land between every line.
    let mut seed = 17u32;
    let count = pixels.min(4096);
    for n in 0..count {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let i = ((n as u64 * 65536 + (seed >> 16) as u64) * pixels as u64 / (count as u64 * 65536)) as usize;
        if let Some(mask) = alpha {
            let x = (i as u64 % u64::from(w)) * u64::from(mask.width) / u64::from(w);
            let y = (i as u64 / u64::from(w)) * u64::from(mask.height) / u64::from(h);
            let opacity = mask.data[(y * u64::from(mask.width) + x) as usize];
            transparent |= opacity < 240;
            if opacity < 12 {
                continue;
            }
        }
        let y = match image {
            ImageData::Luma(gray) => gray.data[i],
            ImageData::Rgb(rgb) => {
                let sample = rgb.data.as_chunks::<3>().0[i];
                let y = luma(sample);
                // Cream stock and the pale background plane of a segmented scan are paper.
                coloured += i32::from(spread(sample) > if y >= 200 { 64 } else { 28 });
                y
            }
        };
        visible += 1;
        paper += i32::from(y >= 200);
        dark += i32::from(y <= 80);
    }
    if visible == 0 {
        return false;
    }
    // Require a dominant paper peak and few midtones, or transparent dark line work.
    // A small stamp or highlighter need not disqualify an otherwise neutral page.
    let scan = paper_sized && paper * 100 >= visible * 56 && (paper + dark) * 100 >= visible * 78;
    let drawing = transparent && dark * 100 >= visible * 80;
    if (!scan && !drawing && !glyph) || coloured * 100 > visible * if scan { 8 } else { 1 } {
        return false;
    }
    // Scanner shadows and off-white stock shouldn't turn into luminous borders.
    let ramp: [[u8; 4]; 256] = std::array::from_fn(|i| {
        let value = if scan { (i.saturating_sub(16) * 255 / 206).min(255) } else { i };
        neutral(value as u8, 255)
    });
    match image {
        ImageData::Luma(gray) => {
            for p in &mut gray.data {
                *p = ramp[*p as usize][0];
            }
            true
        }
        ImageData::Rgb(rgb) => {
            for sample in rgb.data.as_chunks_mut::<3>().0 {
                let [r, g, b, _] = ramp[luma(*sample) as usize];
                // Ease from paper into coloured marks, rather than leaving a bright fringe
                // where scanner noise crosses a chroma threshold.
                let weight = spread(*sample).saturating_sub(64).min(64);
                *sample = if weight == 0 {
                    [r, g, b]
                } else {
                    let [x, y, z] = *sample;
                    let [u, v, w, _] = PageTheme::Night.ink([x, y, z, 255], false);
                    let t = u16::from(weight);
                    let mix = |a, b| ((u16::from(a) * (64 - t) + u16::from(b) * t) / 64) as u8;
                    [mix(r, u), mix(g, v), mix(b, w)]
                };
            }
            false
        }
    }
}
