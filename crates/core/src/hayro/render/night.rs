//! Applied once, before a paint reaches either the CPU canvas or a recorded GPU scene.
use crate::PageTheme;
use crate::render::{oklab_gamut, oklab_to_srgb, rgb8_to_oklab};
use hayro_interpret::{ImageData, LumaData, RgbData};
use std::sync::LazyLock;
use vello_cpu::color::{AlphaColor, LinearSrgb, Oklab, Srgb};

impl PageTheme {
    /// Map a straight-alpha sRGB paint, including text drawn by the viewer over an edited page.
    pub fn ink(self, rgba: [u8; 4], text: bool) -> [u8; 4] {
        self.paint(rgba, text, false)
    }

    pub fn paint(self, rgba: [u8; 4], text: bool, highlight: bool) -> [u8; 4] {
        if self.is_original() {
            return rgba;
        }
        let [r, g, b, a] = rgba;
        match self {
            Self::Original => rgba,
            Self::Night | Self::NightInverted => {
                if r == g && g == b {
                    neutral(r, a)
                } else {
                    night(AlphaColor::from_rgba8(r, g, b, a), text, highlight).to_rgba8().to_u8_array()
                }
            }
            _ => {
                if r == g && g == b {
                    let rgb = neutral_rgb(self, r);
                    [rgb[0], rgb[1], rgb[2], a]
                } else {
                    let (paper_ok, ink_ok) = poles(self);
                    map_colored(self, AlphaColor::from_rgba8(r, g, b, a), paper_ok, ink_ok, text, highlight)
                        .to_rgba8()
                        .to_u8_array()
                }
            }
        }
    }

    /// A mesh commonly repeats the same 8-bit colour across hundreds of adjacent pixels.
    /// Cache the unassociated colour, not the alpha, and keep the day path allocation-free.
    pub fn texture_mapper(self) -> impl FnMut([f32; 4]) -> AlphaColor<Srgb> {
        let mut cache = (!self.is_original()).then(|| vec![None; 256]);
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

    pub fn shade(self, rgba: [f32; 4]) -> AlphaColor<Srgb> {
        let color = AlphaColor::new(rgba);
        if self.is_original() {
            return color;
        }
        match self {
            Self::Night | Self::NightInverted => night(color, false, false),
            _ => {
                let (paper_ok, ink_ok) = poles(self);
                map_colored(self, color, paper_ok, ink_ok, false, false)
            }
        }
    }

    /// Adapt a straight-alpha RGBA8 image with the same rules decoded PDF images use. Returns
    /// [`adapt`]'s result, which is always `false` here because the input is RGB (only an
    /// in-place mapped single-channel image reports `true`).
    pub fn adapt_rgba_image(self, rgba: &mut [u8], width: u32, height: u32, paper_sized: bool, glyph: bool) -> bool {
        if self.is_original() || width == 0 || height == 0 {
            return false;
        }
        let Some(pixels) = (width as usize).checked_mul(height as usize) else { return false };
        let Some(rgba_len) = pixels.checked_mul(4) else { return false };
        if rgba.len() < rgba_len {
            return false;
        }
        let mut rgb = Vec::with_capacity(pixels.saturating_mul(3));
        let mut transparent = false;
        for px in rgba[..rgba_len].chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
            transparent |= px[3] != 255;
        }
        let mut image = ImageData::Rgb(RgbData { data: rgb, width, height, interpolate: false, scale_factors: (1.0, 1.0) });
        let alpha = transparent.then(|| {
            let mut mask = Vec::with_capacity(pixels);
            for px in rgba[..rgba_len].chunks_exact(4) {
                mask.push(px[3]);
            }
            LumaData { data: mask, width, height, interpolate: false, scale_factors: (1.0, 1.0) }
        });
        let adapted = adapt(self, &mut image, alpha.as_ref(), paper_sized, glyph);
        match image {
            ImageData::Rgb(rgb) if rgb.data.len() == pixels * 3 && rgb.width == width && rgb.height == height => {
                for (px, sample) in rgba[..rgba_len].chunks_exact_mut(4).zip(rgb.data.chunks_exact(3)) {
                    px[..3].copy_from_slice(sample);
                }
            }
            _ => {}
        }
        adapted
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

fn color_rgb(color: AlphaColor<Srgb>) -> [u8; 3] {
    let [r, g, b, _] = color.to_rgba8().to_u8_array();
    [r, g, b]
}

fn pole_pair(paper: [u8; 3], ink: [u8; 3]) -> ([f32; 3], [f32; 3]) {
    (rgb8_to_oklab(paper), rgb8_to_oklab(ink))
}

static DARK_POLES: LazyLock<([f32; 3], [f32; 3])> =
    LazyLock::new(|| pole_pair(PageTheme::DARK_PAPER, PageTheme::DARK_INK));
static SEPIA_POLES: LazyLock<([f32; 3], [f32; 3])> =
    LazyLock::new(|| pole_pair(PageTheme::SEPIA_PAPER, PageTheme::SEPIA_INK));
static SAGE_POLES: LazyLock<([f32; 3], [f32; 3])> =
    LazyLock::new(|| pole_pair(PageTheme::SAGE_PAPER, PageTheme::SAGE_INK));

fn poles(theme: PageTheme) -> ([f32; 3], [f32; 3]) {
    match theme {
        PageTheme::Original => ([1.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
        PageTheme::Night | PageTheme::NightInverted => *DARK_POLES,
        PageTheme::Sepia => *SEPIA_POLES,
        PageTheme::Sage => *SAGE_POLES,
        PageTheme::Custom { paper, ink, .. } => pole_pair(paper, ink),
    }
}

fn build_light_ramp(paper: [u8; 3], ink: [u8; 3]) -> [[u8; 3]; 256] {
    let (paper_ok, ink_ok) = pole_pair(paper, ink);
    std::array::from_fn(|g| {
        let g8 = g as u8;
        if g8 == 0 {
            return ink;
        }
        if g8 == 255 {
            return paper;
        }
        let g32 = u32::from(g8);
        let t = (g32 * (765 + g32)) as f32 / 260100.0;
        let l = ink_ok[0] + (paper_ok[0] - ink_ok[0]) * t;
        let a = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * t;
        let b = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * t;
        color_rgb(oklab_to_srgb(l, a, b, 1.0))
    })
}

static SEPIA_RAMP: LazyLock<[[u8; 3]; 256]> =
    LazyLock::new(|| build_light_ramp(PageTheme::SEPIA_PAPER, PageTheme::SEPIA_INK));
static SAGE_RAMP: LazyLock<[[u8; 3]; 256]> =
    LazyLock::new(|| build_light_ramp(PageTheme::SAGE_PAPER, PageTheme::SAGE_INK));

fn dark_custom_neutral(paper: [u8; 3], ink: [u8; 3], gray: u8) -> [u8; 3] {
    if gray == 0 {
        return ink;
    }
    if gray == 255 {
        return paper;
    }
    let (paper_ok, ink_ok) = pole_pair(paper, ink);
    let g = f32::from(gray);
    let t = (g * (765.0 + g)) / 260100.0;
    let l = ink_ok[0] + (paper_ok[0] - ink_ok[0]) * t;
    let a = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * t;
    let b = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * t;
    color_rgb(oklab_gamut(l, a, b, 0.0, 0.0, 1.0, 7))
}

fn light_custom_neutral(paper: [u8; 3], ink: [u8; 3], gray: u8) -> [u8; 3] {
    if gray == 0 {
        return ink;
    }
    if gray == 255 {
        return paper;
    }
    let (paper_ok, ink_ok) = pole_pair(paper, ink);
    let g = u32::from(gray);
    let t = (g * (765 + g)) as f32 / 260100.0;
    let l = ink_ok[0] + (paper_ok[0] - ink_ok[0]) * t;
    let a = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * t;
    let b = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * t;
    color_rgb(oklab_to_srgb(l, a, b, 1.0))
}

fn neutral_rgb(theme: PageTheme, gray: u8) -> [u8; 3] {
    match theme {
        PageTheme::Original => [gray, gray, gray],
        PageTheme::Night | PageTheme::NightInverted => {
            let [r, g, b, _] = neutral(gray, 255);
            [r, g, b]
        }
        PageTheme::Sepia => SEPIA_RAMP[gray as usize],
        PageTheme::Sage => SAGE_RAMP[gray as usize],
        PageTheme::Custom { paper, ink, .. } if theme.is_dark() => dark_custom_neutral(paper, ink, gray),
        PageTheme::Custom { paper, ink, .. } => light_custom_neutral(paper, ink, gray),
    }
}

fn custom_dark_color(
    color: AlphaColor<Srgb>,
    paper_ok: [f32; 3],
    ink_ok: [f32; 3],
    text: bool,
    highlight: bool,
) -> AlphaColor<Srgb> {
    let [r, g, blue, alpha] = color.components;
    let spread = r.max(g).max(blue) - r.min(g).min(blue);
    let [l, a, b, _] = color.convert::<Oklab>().components;
    let accent = (spread * 2.5).min(1.0);
    let gray = ((r * 0.213 + g * 0.715 + blue * 0.072) * 255.0).round() as u8;
    let g_f = f32::from(gray);
    let t = (g_f * (765.0 + g_f)) / 260100.0;
    let l_paper = paper_ok[0];
    let l_ink = ink_ok[0];
    let a_n = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * t;
    let b_n = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * t;
    let base_l = l_ink + (l_paper - l_ink) * t;
    let vivid = if highlight {
        l_paper + (l_ink - l_paper) * 0.33
    } else if text {
        l_paper + (l_ink - l_paper) * 0.82
    } else {
        (l_ink + 0.05 - l * (l_ink - l_paper))
            .max(l * 0.91)
            .max(l_paper + (l_ink - l_paper) * 0.55)
            .clamp(0.0, 1.0)
    };
    let target_l = base_l + (vivid - base_l) * accent;
    let target_a = a_n + (a - a_n) * accent;
    let target_b = b_n + (b - b_n) * accent;
    oklab_gamut(target_l, target_a, target_b, a_n, b_n, alpha, 7)
}

fn tinted_light_color(
    color: AlphaColor<Srgb>,
    paper_ok: [f32; 3],
    ink_ok: [f32; 3],
    text: bool,
    highlight: bool,
) -> AlphaColor<Srgb> {
    let [r, g, blue, alpha] = color.components;
    let spread = r.max(g).max(blue) - r.min(g).min(blue);
    let [l, a, b, _] = color.convert::<Oklab>().components;
    let accent = (spread * 2.5).min(1.0);
    let gray = ((r * 0.213 + g * 0.715 + blue * 0.072) * 255.0).round().clamp(0.0, 255.0) as u32;
    let t = (gray * (765 + gray)) as f32 / 260100.0;
    let l_paper = paper_ok[0];
    let l_ink = ink_ok[0];
    let l_n = l_ink + (l_paper - l_ink) * t;
    let a_n = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * t;
    let b_n = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * t;
    let target_l = if highlight {
        l_ink + (l_paper - l_ink) * l
    } else if text {
        l_n
    } else {
        let l_vivid = (l * l_paper).clamp(l_ink, l_paper);
        l_n + (l_vivid - l_n) * accent
    };
    let target_a = a_n + (a - a_n) * accent;
    let target_b = b_n + (b - b_n) * accent;
    oklab_gamut(target_l, target_a, target_b, a_n, b_n, alpha, 7)
}

fn map_colored(
    theme: PageTheme,
    color: AlphaColor<Srgb>,
    paper_ok: [f32; 3],
    ink_ok: [f32; 3],
    text: bool,
    highlight: bool,
) -> AlphaColor<Srgb> {
    if theme.is_dark() {
        custom_dark_color(color, paper_ok, ink_ok, text, highlight)
    } else {
        tinted_light_color(color, paper_ok, ink_ok, text, highlight)
    }
}

/// Decide on the whole decoded source, before tile clipping, alpha premultiplication or
/// image resampling. Colour spaces (including ICC and CMYK) have already become RGB or gray.
/// Returns true for a mapped single-channel image so expansion can add the paper's blue tint.
pub(super) fn adapt(
    theme: PageTheme,
    image: &mut ImageData,
    alpha: Option<&LumaData>,
    paper_sized: bool,
    glyph: bool,
) -> bool {
    if theme.is_original() {
        return false;
    }
    if theme.keep_images() && !paper_sized && !glyph && alpha.is_none() {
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
    let classified = (scan || drawing || glyph) && coloured * 100 <= visible * if scan { 8 } else { 1 };
    if classified {
        // Scanner shadows and off-white stock shouldn't turn into luminous borders.
        let ramp: [[u8; 3]; 256] = std::array::from_fn(|i| {
            let value = if scan { (i.saturating_sub(16) * 255 / 206).min(255) } else { i };
            neutral_rgb(theme, value as u8)
        });
        if let ImageData::Luma(gray) = image {
            if matches!(theme, PageTheme::Night | PageTheme::NightInverted) {
                for p in &mut gray.data {
                    *p = ramp[*p as usize][0];
                }
                return true;
            }
            let data: Vec<u8> = gray.data.iter().flat_map(|&p| ramp[p as usize]).collect();
            let width = gray.width;
            let height = gray.height;
            let interpolate = gray.interpolate;
            let scale_factors = gray.scale_factors;
            *image = ImageData::Rgb(RgbData { data, width, height, interpolate, scale_factors });
            return false;
        }
        if let ImageData::Rgb(rgb) = image {
            for sample in rgb.data.as_chunks_mut::<3>().0 {
                let [r, g, b] = ramp[luma(*sample) as usize];
                // Ease from paper into coloured marks, rather than leaving a bright fringe
                // where scanner noise crosses a chroma threshold.
                let weight = spread(*sample).saturating_sub(64).min(64);
                *sample = if weight == 0 {
                    [r, g, b]
                } else {
                    let [x, y, z] = *sample;
                    let [u, v, w, _] = theme.ink([x, y, z, 255], false);
                    let t = u16::from(weight);
                    let mix = |a, b| ((u16::from(a) * (64 - t) + u16::from(b) * t) / 64) as u8;
                    [mix(r, u), mix(g, v), mix(b, w)]
                };
            }
        }
        return false;
    }
    if theme.is_dark() && !theme.keep_images() {
        let ramp: [[u8; 3]; 256] = std::array::from_fn(|i| neutral_rgb(theme, i as u8));
        if let ImageData::Luma(gray) = image {
            if theme == PageTheme::NightInverted {
                for p in &mut gray.data {
                    *p = ramp[*p as usize][0];
                }
                return true;
            }
            let data: Vec<u8> = gray.data.iter().flat_map(|&p| ramp[p as usize]).collect();
            let width = gray.width;
            let height = gray.height;
            let interpolate = gray.interpolate;
            let scale_factors = gray.scale_factors;
            *image = ImageData::Rgb(RgbData { data, width, height, interpolate, scale_factors });
            return false;
        }
        if let ImageData::Rgb(rgb) = image {
            let (paper_ok, ink_ok) = poles(theme);
            let l_paper = paper_ok[0];
            let l_ink = ink_ok[0];
            let mut cache = vec![u64::MAX; 4096];
            for sample in rgb.data.as_chunks_mut::<3>().0 {
                let [r, g, b] = *sample;
                if r == g && g == b {
                    *sample = ramp[r as usize];
                    continue;
                }
                let key = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                let slot = (key.wrapping_mul(2654435761) >> 20) as usize & 4095;
                let packed = cache[slot];
                let out = if packed != u64::MAX && (packed >> 24) as u32 == key {
                    let o = packed as u32 & 0xFFFFFF;
                    [(o >> 16) as u8, (o >> 8) as u8, o as u8]
                } else {
                    let color = AlphaColor::<Srgb>::from_rgba8(r, g, b, 255);
                    let [l, a, b_ch, _] = color.convert::<Oklab>().components;
                    let rf = f32::from(r) / 255.0;
                    let gf = f32::from(g) / 255.0;
                    let bf = f32::from(b) / 255.0;
                    let spread_f = rf.max(gf).max(bf) - rf.min(gf).min(bf);
                    let accent = (spread_f * 2.5).min(1.0);
                    let target_l = l_ink + (l_paper - l_ink) * l;
                    let a_n = ink_ok[1] + (paper_ok[1] - ink_ok[1]) * l;
                    let b_n = ink_ok[2] + (paper_ok[2] - ink_ok[2]) * l;
                    let target_a = a_n + (a - a_n) * accent;
                    let target_b = b_n + (b_ch - b_n) * accent;
                    let mapped = oklab_gamut(target_l, target_a, target_b, a_n, b_n, 1.0, 7);
                    let out = color_rgb(mapped);
                    let packed_out =
                        (u64::from(out[0]) << 16) | (u64::from(out[1]) << 8) | u64::from(out[2]);
                    cache[slot] = (u64::from(key) << 24) | packed_out;
                    out
                };
                *sample = out;
            }
        }
        return false;
    }
    false
}
