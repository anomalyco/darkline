//! Render requests, bitmaps and cancellation.

use crate::geom::{PixelRect, Size, Transform};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use vello_cpu::color::{AlphaColor, LinearSrgb, Oklab, Srgb};

/// An appearance of a rendered page, never a property of the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageTheme {
    #[default]
    Original,
    Sepia,
    Sage,
    /// Dark paper with light ink; colour images keep their original colours
    /// (monochrome scans, transparent dark line art, Type 3 glyphs and 1-bit
    /// stencil masks still adapt).
    Night,
    /// Same dark paper and ink as [`Self::Night`], also inverting raster image
    /// lightness while preserving hue.
    NightInverted,
    /// User-chosen sRGB paper and ink poles. `invert_images` is only meaningful
    /// when `paper` is strictly darker than `ink`; [`Self::custom`] forces it
    /// to `false` for light (or equal-luminance) pairs.
    Custom { paper: [u8; 3], ink: [u8; 3], invert_images: bool },
}

impl PageTheme {
    pub const SEPIA_PAPER: [u8; 3] = [0xF6, 0xEE, 0xDB];
    pub const SEPIA_INK: [u8; 3] = [0x3C, 0x2F, 0x1D];
    pub const SAGE_PAPER: [u8; 3] = [0xE3, 0xEC, 0xE3];
    pub const SAGE_INK: [u8; 3] = [0x1F, 0x2E, 0x24];
    pub const DARK_PAPER: [u8; 3] = [0x18, 0x18, 0x1A];
    pub const DARK_INK: [u8; 3] = [0xD8, 0xD8, 0xDA];
    pub const DEFAULT_CUSTOM_PAPER: [u8; 3] = [0xFA, 0xF4, 0xE8];
    pub const DEFAULT_CUSTOM_INK: [u8; 3] = [0x3B, 0x30, 0x26];
    /// Six curated `(paper, ink)` pairs for the Custom colour editor, in UI order:
    /// Cream, Soft green, Pale blue, Warm dark, Dark slate, Black.
    pub const CUSTOM_SWATCHES: [([u8; 3], [u8; 3]); 6] = [
        ([0xFA, 0xF4, 0xE8], [0x3B, 0x30, 0x26]), // Cream (11.71:1, also default)
        ([0xCF, 0xE6, 0xD2], [0x1C, 0x2B, 0x20]), // Soft green (11.23:1)
        ([0xE8, 0xEE, 0xF4], [0x1F, 0x29, 0x33]), // Pale blue (12.62:1)
        ([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3]), // Warm dark (12.82:1)
        ([0x1E, 0x22, 0x2A], [0xDC, 0xE2, 0xEC]), // Dark slate (12.25:1)
        ([0x00, 0x00, 0x00], [0xD0, 0xD0, 0xD2]), // Black (13.63:1)
    ];
    pub const MIN_CONTRAST: f32 = 4.5;

    pub const fn from_dark(dark: bool) -> Self {
        if dark { Self::Night } else { Self::Original }
    }

    pub const fn dark(keep_images: bool) -> Self {
        if keep_images { Self::Night } else { Self::NightInverted }
    }

    pub fn custom(paper: [u8; 3], ink: [u8; 3], keep_images: bool) -> Self {
        let invert_images = !keep_images && relative_luminance(paper) < relative_luminance(ink);
        Self::Custom { paper, ink, invert_images }
    }

    pub const fn is_original(self) -> bool {
        matches!(self, Self::Original)
    }

    pub fn is_dark(self) -> bool {
        match self {
            Self::Original | Self::Sepia | Self::Sage => false,
            Self::Night | Self::NightInverted => true,
            Self::Custom { paper, ink, .. } => relative_luminance(paper) < relative_luminance(ink),
        }
    }

    pub fn is_custom(self) -> bool {
        matches!(self, Self::Custom { .. })
    }

    pub fn keep_images(self) -> bool {
        match self {
            Self::NightInverted => false,
            Self::Custom { paper, ink, invert_images } => {
                !(invert_images && relative_luminance(paper) < relative_luminance(ink))
            }
            _ => true,
        }
    }

    pub fn with_keep_images(self, keep: bool) -> Self {
        match self {
            Self::Night | Self::NightInverted => Self::dark(keep),
            Self::Custom { paper, ink, .. } => Self::custom(paper, ink, keep),
            other => other,
        }
    }

    /// Opaque sRGB, also used behind tiles while a page is loading.
    pub const fn paper(self) -> [u8; 4] {
        match self {
            Self::Original => [255, 255, 255, 255],
            Self::Sepia => [0xF6, 0xEE, 0xDB, 255],
            Self::Sage => [0xE3, 0xEC, 0xE3, 255],
            Self::Night | Self::NightInverted => [0x18, 0x18, 0x1A, 255],
            Self::Custom { paper, .. } => [paper[0], paper[1], paper[2], 255],
        }
    }

    /// Opaque sRGB ink colour.
    pub const fn ink_color(self) -> [u8; 4] {
        match self {
            Self::Original => [0, 0, 0, 255],
            Self::Sepia => [0x3C, 0x2F, 0x1D, 255],
            Self::Sage => [0x1F, 0x2E, 0x24, 255],
            Self::Night | Self::NightInverted => [0xD8, 0xD8, 0xDA, 255],
            Self::Custom { ink, .. } => [ink[0], ink[1], ink[2], 255],
        }
    }

    pub fn to_bits(self) -> u64 {
        let kind = match self {
            Self::Original => 0u64,
            Self::Night | Self::NightInverted => 1,
            Self::Sepia => 2,
            Self::Sage => 3,
            Self::Custom { .. } => 4,
        };
        let mut bits = kind;
        if matches!(self, Self::NightInverted)
            || matches!(self, Self::Custom { invert_images: true, .. } if self.is_dark())
        {
            bits |= 8;
        }
        if let Self::Custom { paper, ink, .. } = self {
            let p = (u64::from(paper[0]) << 16) | (u64::from(paper[1]) << 8) | u64::from(paper[2]);
            let i = (u64::from(ink[0]) << 16) | (u64::from(ink[1]) << 8) | u64::from(ink[2]);
            bits |= p << 8;
            bits |= i << 32;
        }
        bits
    }

    pub fn from_bits(bits: u64) -> Self {
        match bits & 7 {
            0 => Self::Original,
            1 => if bits & 8 != 0 { Self::NightInverted } else { Self::Night },
            2 => Self::Sepia,
            3 => Self::Sage,
            4 => {
                let p = ((bits >> 8) & 0xFFFFFF) as u32;
                let i = ((bits >> 32) & 0xFFFFFF) as u32;
                let paper = [(p >> 16) as u8, (p >> 8) as u8, p as u8];
                let ink = [(i >> 16) as u8, (i >> 8) as u8, i as u8];
                Self::custom(paper, ink, (bits & 8) == 0)
            }
            _ => Self::Original,
        }
    }
}

/// Per-tab override choice, five concrete presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PagePreset {
    #[default]
    Original,
    Sepia,
    Sage,
    Dark,
    Custom,
}

impl PagePreset {
    pub const ALL: [Self; 5] = [Self::Original, Self::Sepia, Self::Sage, Self::Dark, Self::Custom];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Sepia => "sepia",
            Self::Sage => "sage",
            Self::Dark => "dark",
            Self::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("original") || s.eq_ignore_ascii_case("light") {
            Some(Self::Original)
        } else if s.eq_ignore_ascii_case("sepia") {
            Some(Self::Sepia)
        } else if s.eq_ignore_ascii_case("sage") {
            Some(Self::Sage)
        } else if s.eq_ignore_ascii_case("dark") || s.eq_ignore_ascii_case("night") {
            Some(Self::Dark)
        } else if s.eq_ignore_ascii_case("custom") {
            Some(Self::Custom)
        } else {
            None
        }
    }

    pub fn resolve(self, custom_paper: [u8; 3], custom_ink: [u8; 3], keep_images: bool) -> PageTheme {
        match self {
            Self::Original => PageTheme::Original,
            Self::Sepia => PageTheme::Sepia,
            Self::Sage => PageTheme::Sage,
            Self::Dark => PageTheme::dark(keep_images),
            Self::Custom => PageTheme::custom(custom_paper, custom_ink, keep_images),
        }
    }
}

/// Global default appearance, six choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageAppearance {
    FollowApp,
    #[default]
    Original,
    Sepia,
    Sage,
    Dark,
    Custom,
}

impl PageAppearance {
    pub const ALL: [Self; 6] = [Self::FollowApp, Self::Original, Self::Sepia, Self::Sage, Self::Dark, Self::Custom];

    pub const fn id(self) -> &'static str {
        match self {
            Self::FollowApp => "follow-app",
            Self::Original => "original",
            Self::Sepia => "sepia",
            Self::Sage => "sage",
            Self::Dark => "dark",
            Self::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("follow-app") || s.eq_ignore_ascii_case("system") {
            Some(Self::FollowApp)
        } else if s.eq_ignore_ascii_case("original") || s.eq_ignore_ascii_case("light") {
            Some(Self::Original)
        } else if s.eq_ignore_ascii_case("sepia") {
            Some(Self::Sepia)
        } else if s.eq_ignore_ascii_case("sage") {
            Some(Self::Sage)
        } else if s.eq_ignore_ascii_case("dark") || s.eq_ignore_ascii_case("night") {
            Some(Self::Dark)
        } else if s.eq_ignore_ascii_case("custom") {
            Some(Self::Custom)
        } else {
            None
        }
    }

    pub const fn preset(self, app_dark: bool) -> PagePreset {
        match self {
            Self::FollowApp => if app_dark { PagePreset::Dark } else { PagePreset::Original },
            Self::Original => PagePreset::Original,
            Self::Sepia => PagePreset::Sepia,
            Self::Sage => PagePreset::Sage,
            Self::Dark => PagePreset::Dark,
            Self::Custom => PagePreset::Custom,
        }
    }

    pub fn resolve(self, app_dark: bool, custom_paper: [u8; 3], custom_ink: [u8; 3], keep_images: bool) -> PageTheme {
        self.preset(app_dark).resolve(custom_paper, custom_ink, keep_images)
    }
}

/// WCAG 2.1 relative luminance of an sRGB colour.
pub fn relative_luminance(rgb: [u8; 3]) -> f32 {
    fn channel(c: u8) -> f32 {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    0.2126 * channel(rgb[0]) + 0.7152 * channel(rgb[1]) + 0.0722 * channel(rgb[2])
}

pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let a = relative_luminance(a);
    let b = relative_luminance(b);
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// Rounds a contrast ratio down to one decimal place so it never overstates contrast.
pub fn format_contrast_floor(ratio: f32) -> String {
    let tenths = (ratio * 10.0).floor().max(10.0) as u32;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_body(s: &str) -> &str {
    let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
    s.strip_prefix('#').unwrap_or(s)
}

pub fn parse_hex_rgb_exact(s: &str) -> Option<[u8; 3]> {
    let body = hex_body(s);
    if body.len() != 6 || !body.is_ascii() {
        return None;
    }
    let b = body.as_bytes();
    let r = hex_nibble(b[0])? * 16 + hex_nibble(b[1])?;
    let g = hex_nibble(b[2])? * 16 + hex_nibble(b[3])?;
    let bl = hex_nibble(b[4])? * 16 + hex_nibble(b[5])?;
    Some([r, g, bl])
}

pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let body = hex_body(s);
    if !body.is_ascii() {
        return None;
    }
    let b = body.as_bytes();
    match b.len() {
        6 => {
            let r = hex_nibble(b[0])? * 16 + hex_nibble(b[1])?;
            let g = hex_nibble(b[2])? * 16 + hex_nibble(b[3])?;
            let bl = hex_nibble(b[4])? * 16 + hex_nibble(b[5])?;
            Some([r, g, bl])
        }
        3 => {
            let r = hex_nibble(b[0])? * 17;
            let g = hex_nibble(b[1])? * 17;
            let bl = hex_nibble(b[2])? * 17;
            Some([r, g, bl])
        }
        _ => None,
    }
}

pub fn is_hex_draft_valid(s: &str) -> bool {
    let body = hex_body(s);
    body.len() <= 6 && body.as_bytes().iter().all(|&b| hex_nibble(b).is_some())
}

pub fn format_hex_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// Raise ink/paper contrast toward 7:1 while keeping the ink's OKLab hue/chroma when possible.
pub fn improve_ink_contrast(paper: [u8; 3], ink: [u8; 3]) -> [u8; 3] {
    if contrast_ratio(paper, ink) >= 7.0 {
        return ink;
    }
    let [l_ink, a, b] = rgb8_to_oklab(ink);
    let want_light = relative_luminance(paper) < relative_luminance(ink);
    let search = |toward: f32| -> Option<[u8; 3]> {
        for i in 1..=256 {
            let q = i as f32 / 256.0;
            let l = l_ink + (toward - l_ink) * q;
            let c = oklab_to_srgb(l, a, b, 1.0).to_rgba8().to_u8_array();
            let rgb = [c[0], c[1], c[2]];
            if contrast_ratio(paper, rgb) >= 7.0 {
                return Some(rgb);
            }
        }
        None
    };
    let toward = if want_light { 1.0 } else { 0.0 };
    if let Some(c) = search(toward) {
        return c;
    }
    let opposite = if want_light { 0.0 } else { 1.0 };
    if let Some(c) = search(opposite) {
        return c;
    }
    let black = [0, 0, 0];
    let white = [255, 255, 255];
    if contrast_ratio(paper, black) >= contrast_ratio(paper, white) { black } else { white }
}

pub(crate) fn rgb8_to_oklab(rgb: [u8; 3]) -> [f32; 3] {
    let [l, a, b, _] = AlphaColor::<Srgb>::from_rgba8(rgb[0], rgb[1], rgb[2], 255)
        .convert::<Oklab>()
        .components;
    [l, a, b]
}

pub(crate) fn oklab_to_srgb(l: f32, a: f32, b: f32, alpha: f32) -> AlphaColor<Srgb> {
    oklab_gamut(l, a, b, 0.0, 0.0, alpha, 7)
}

/// Chroma bisection into linear sRGB, keeping a neutral tint centre fixed.
pub(crate) fn oklab_gamut(
    l: f32,
    a: f32,
    b: f32,
    center_a: f32,
    center_b: f32,
    alpha: f32,
    steps: usize,
) -> AlphaColor<Srgb> {
    let at = |c: f32| {
        AlphaColor::<Oklab>::new([l, center_a + (a - center_a) * c, center_b + (b - center_b) * c, alpha])
            .convert::<LinearSrgb>()
    };
    let mut high = 1.0;
    let mut low = 0.0;
    let mut c = high;
    for _ in 0..steps {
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

/// What to rasterise: a region of one page at a scale.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderRequest {
    pub page: usize,
    pub theme: PageTheme,
    /// Device pixels per page-space point (zoom × display scale; 1.0 is 72 dpi).
    pub scale: f32,
    /// Full-precision scale when requested through [`RenderRequest::page_f64`].
    pub scale_exact: Option<f64>,
    /// The pixels to produce, in the page's pixel grid at `scale`. `None` renders the whole page.
    pub region: Option<PixelRect>,
    /// Draw annotation appearances (form fields, stamps). On by default.
    pub annotations: bool,
    /// Draw the annotations a viewer shows at one size at any zoom: notes (`/Text`) and their
    /// pop-ups. On by default (printing, export); off where the app draws its own markers for
    /// them, on screen (`tiles`).
    pub no_zoom: bool,
    /// Rasteriser threads inside this one render (0: the calling thread only). Worth it for a
    /// whole heavy page; tiles already render in parallel with each other.
    pub threads: u16,
    /// Draw a region from the page's cached display list (interpreted once per page and scale)
    /// instead of interpreting the page again. On by default; whole pages always draw directly.
    pub display_list: bool,
    /// While another thread records this scale's display list, return a placeholder from a
    /// recorded scale (`Bitmap::provisional`) instead of waiting. Off by default.
    pub provisional_ok: bool,
    /// Straight-alpha sRGB. Opaque white selects the theme’s paper; with
    /// alpha below 255 the bitmap carries that alpha where nothing is drawn.
    pub background: [u8; 4],
    /// Annotations left out, by their places in the page's `/Annots` (`PageAnnot::index`): those an
    /// editor draws itself while they're moved or typed in. Drawn directly, not from a display list.
    pub hidden_annots: Vec<usize>,
}

impl RenderRequest {
    pub fn page(page: usize, scale: f32) -> Self {
        Self { page, theme: PageTheme::Original, scale, scale_exact: None, region: None, annotations: true, no_zoom: true, threads: 0, display_list: true, provisional_ok: false, background: [255, 255, 255, 255], hidden_annots: Vec::new() }
    }
    /// Like [`Self::page`], keeping `scale` at full `f64` precision for page-to-pixel mapping.
    pub fn page_f64(page: usize, scale: f64) -> Self {
        Self { page, theme: PageTheme::Original, scale: scale as f32, scale_exact: Some(scale), region: None, annotations: true, no_zoom: true, threads: 0, display_list: true, provisional_ok: false, background: [255, 255, 255, 255], hidden_annots: Vec::new() }
    }
    /// The exact scale of this request: the `f64` value from [`Self::page_f64`], or the
    /// widened `f32` from [`Self::page`].
    pub fn scale_f64(&self) -> f64 {
        self.scale_exact.unwrap_or(f64::from(self.scale))
    }
    pub fn threads(mut self, threads: u16) -> Self {
        self.threads = threads;
        self
    }
    pub fn region(mut self, region: PixelRect) -> Self {
        self.region = Some(region);
        self
    }
    /// The whole page's pixel size at `scale`.
    pub fn full_pixels(page_size: Size, scale: f32) -> (u32, u32) {
        (
            (page_size.w * scale).ceil().max(1.0) as u32,
            (page_size.h * scale).ceil().max(1.0) as u32,
        )
    }
    /// The whole page's pixel size for this request, using `f64` snapping only when
    /// constructed with an exact `f64` scale so `f32` callers keep their exact sizing.
    pub fn page_pixels(&self, page_size: Size) -> (u32, u32) {
        match self.scale_exact {
            Some(s) => Self::full_pixels_f64(page_size, s),
            None => Self::full_pixels(page_size, self.scale),
        }
    }
    /// The whole page's pixel size at a double-precision `scale`, snapping values
    /// within floating-point roundoff of an integer before `ceil`.
    pub fn full_pixels_f64(page_size: Size, scale: f64) -> (u32, u32) {
        fn extent(dim: f32, scale: f64) -> u32 {
            let v = f64::from(dim) * scale;
            let r = v.round();
            let v = if (v - r).abs() <= v.abs().max(1.0) * 1e-9 { r } else { v.ceil() };
            v.max(1.0).min(f64::from(u32::MAX)) as u32
        }
        (extent(page_size.w, scale), extent(page_size.h, scale))
    }
    /// Whether one render can draw `w` x `h` pixels: 2^28 at most, 16384 x 16384 or 1 GiB of RGBA
    /// (each side within `u16` let a page ask for 17 GB; the fidelity sweep's largest whole page is
    /// 80 million), and 65532 a side, past which vello's tile grid, in fours, overflows `u16`. Tiles
    /// are far smaller.
    pub fn fits(w: u32, h: u32) -> bool {
        w <= u16::MAX as u32 - 3 && h <= u16::MAX as u32 - 3 && u64::from(w) * u64::from(h) <= 1 << 28
    }
    /// The largest scale up to `scale` at which the whole page fits one render ([`Self::fits`]):
    /// a page printed too large for one is drawn less sharp, not left blank.
    pub fn fitting_scale(page_size: Size, scale: f32) -> f32 {
        let area = f64::from(page_size.w.max(1.0)) * f64::from(page_size.h.max(1.0));
        let side = f64::from(page_size.w.max(page_size.h).max(1.0));
        let mut s = f64::from(scale).min(((1u64 << 28) as f64 / area).sqrt()).min(f64::from(u16::MAX - 3) / side) as f32;
        while s > 0.0 && !{
            let (w, h) = Self::full_pixels(page_size, s);
            Self::fits(w, h)
        } {
            s *= 0.999;
        }
        s
    }
    /// The region this request covers, clamped to the page.
    pub fn resolved_region(&self, page_size: Size) -> PixelRect {
        let (fw, fh) = self.page_pixels(page_size);
        match self.region {
            None => PixelRect::new(0, 0, fw, fh),
            Some(r) => {
                let x = r.x.min(fw);
                let y = r.y.min(fh);
                PixelRect::new(x, y, r.w.min(fw - x), r.h.min(fh - y))
            }
        }
    }
}

/// An RGBA8 image: straight alpha, sRGB, rows top first, `width * height * 4` bytes.
/// Pages render onto the request's background (opaque white unless asked otherwise).
#[derive(Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Maps page space to this bitmap's pixels (for OCR: pixel quads back to page space with
    /// the inverse).
    pub page_to_pixel: Transform,
    /// Drawing stopped at the render's budget (a hostile or absurdly heavy page): the bitmap
    /// shows what was drawn until then.
    pub truncated: bool,
    /// Drawn from the page's display list at another scale while its list at this scale is
    /// still being recorded: sharp paths, resampled images. Asking again gives the exact tile.
    pub provisional: bool,
}

impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

impl Bitmap {
    /// A partial image is useful on screen, but must not become a finished file or print job.
    pub fn require_complete(self, page: usize) -> crate::Result<Self> {
        if self.truncated {
            return Err(crate::Error::new(crate::ErrorKind::IncompleteRender, format!("page {} is incomplete: drawing stopped at the renderer’s limit", page + 1)));
        }
        Ok(self)
    }

    pub fn byte_len(&self) -> usize {
        self.data.len()
    }
}

/// A flag a caller sets to stop work it no longer needs. Clone it freely.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
