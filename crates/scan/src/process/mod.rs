//! A scanned page made ready for a PDF, on a worker (100-200 ms an A4 page at 300 dpi, under a
//! feeder's 1-2 s): straightened, its dark feeder backing cropped, its upright turn found,
//! checked for blank, classed as colour, grey or black and white, and encoded.
//!
//! A page turned upright keeps its pixels and gets the page's `/Rotate` instead, so turning costs
//! nothing and the scanner's JPEG can stay as it came. A colour or grey page nothing else changed
//! keeps the scanner's JPEG byte for byte; with [`Options::keep_device_images`] every colour and
//! grey JPEG page does (not straightened or cropped).

mod analyse;
mod burst;
mod encode;
mod illum;
mod photo;
mod raster;

pub use burst::{Filled, GlareStats, detect_thumb_over_text, fill_margin_mask, glare_stats, merge_glare, merge_lowlight};
pub use encode::{Encoded, Encoding};
pub use photo::{Photo, flatten, flatten_rgb_to};

use crate::{ColourMode, Format, Page, Result};
use raster::Raster;

/// How a page's colour is chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "snake_case"))]
pub enum ColourChoice {
    /// Each page as it needs: colour, grey, or black and white.
    #[default]
    Auto,
    Colour,
    Grey,
    BlackAndWhite,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Options {
    /// Straighten text lines skewed up to 5°.
    pub straighten: bool,
    /// Trim the feeder's dark backing.
    pub crop: bool,
    /// Find the turn that shows the text upright ([`Processed::rotate`]).
    pub upright: bool,
    /// Check for blank pages ([`Processed::blank`]; dropping them is the caller's).
    pub detect_blank: bool,
    pub colour: ColourChoice,
    /// Keep the scanner's JPEG for every colour and grey page (not straightened or cropped).
    pub keep_device_images: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { straighten: true, crop: true, upright: true, detect_blank: true, colour: ColourChoice::Auto, keep_device_images: false }
    }
}

/// A page, processed.
#[derive(Clone, Debug, PartialEq)]
pub struct Processed {
    pub image: Encoded,
    pub class: ColourMode,
    /// Blank paper (a speck or show-through at most).
    pub blank: bool,
    /// Degrees it was straightened by (0 if it wasn't).
    pub skew: f32,
    /// Trimmed of the feeder's backing.
    pub cropped: bool,
    /// The page's `/Rotate` that shows it upright: 0, 90, 180 or 270.
    pub rotate: u16,
}

/// Colour pages are kept at 200 dpi (text still reads well, a third the bytes of 300); grey ones
/// at up to 300; black and white at what was scanned.
const COLOUR_DPI: f32 = 200.0;
const GREY_DPI: f32 = 300.0;

/// A black-and-white page with more of it dark than this (at a glance: [`encode::dark_share`]) is
/// kept as compact grey, at this resolution: on the owner's book pages, the five with the table,
/// a hand or the book's edge beside the page (9-19% dark; text pages 0.2-1.6%), OCR found 89-91%
/// of grey's words in black and white, 97% at 150 dpi (88 KB a page).
const DARK_SHARE: f32 = 0.04;
const COMPACT_GREY_DPI: f32 = 150.0;

/// Process one page.
pub fn process(page: &Page, o: &Options) -> Result<Processed> {
    let dpi = if page.dpi[0] >= 50.0 { page.dpi[0] } else { 300.0 };
    let mut r = Raster::decode(&page.image)?;
    let mut grey = r.grey();
    let paper = raster::paper_level(&grey);
    // The page against its own paper, for blank pages, the class and black and white.
    let norm = (o.detect_blank || o.colour == ColourChoice::Auto).then(|| analyse::normalize(&grey, r.w, r.h, dpi, paper));
    let blank = norm.as_ref().is_some_and(|n| o.detect_blank && analyse::blank(n, r.w, r.h, dpi, paper));
    let class = match o.colour {
        ColourChoice::Auto => analyse::class((r.ch == 3).then_some(&r.data[..]), &grey, norm.as_ref().expect("made for Auto"), r.w, r.h, dpi, paper),
        ColourChoice::Colour if r.ch == 3 => ColourMode::Colour,
        ColourChoice::Colour | ColourChoice::Grey => ColourMode::Grey,
        ColourChoice::BlackAndWhite => ColourMode::BlackAndWhite,
    };
    // The scanner's own JPEG, kept when it is what the page needs.
    let jpeg_fits = page.image.format == Format::Jpeg && class != ColourMode::BlackAndWhite && (r.ch == 3) == (class == ColourMode::Colour);
    let rotate = |grey: &[u8], w, h| if o.upright && !blank { analyse::upright(grey, w, h, dpi, paper) } else { 0 };
    if jpeg_fits && o.keep_device_images {
        let rotate = rotate(&grey, r.w, r.h);
        return Ok(Processed { image: unchanged(page, &r, dpi), class, blank, skew: 0.0, cropped: false, rotate });
    }

    let mut skew = 0.0;
    if o.straighten && !blank {
        let a = analyse::skew(&grey, r.w, r.h, dpi, paper);
        // Under 0.2° isn't seen, and turning blurs a little.
        if a.abs() >= 0.2 {
            let fill = if r.ch == 3 { paper_rgb(&r, &grey, paper) } else { [paper; 3] };
            r = r.rotate(a, fill);
            grey = r.grey();
            skew = a;
        }
    }
    let mut cropped = false;
    if o.crop
        && let Some(rect) = analyse::backing(&grey, r.w, r.h, paper)
    {
        r = r.crop(rect);
        grey = r.grey();
        cropped = true;
    }
    let rotate = rotate(&grey, r.w, r.h);
    let changed = skew != 0.0 || cropped;
    let target = if class == ColourMode::Colour { COLOUR_DPI } else { GREY_DPI };
    if jpeg_fits && !changed && dpi <= target + 1.0 {
        return Ok(Processed { image: unchanged(page, &r, dpi), class, blank, skew, cropped, rotate });
    }
    // Paper-Supported Field illumination & shadow flattening for Colour/Grey pages (flattened
    // photos arrive as Format::Raw, never unchanged scanner JPEGs; safe no-op on blank/full-bleed).
    let flatten_light = !blank && matches!(page.image.format, Format::Raw(_));
    let mut class = class;
    let image = match class {
        ColourMode::BlackAndWhite => {
            // Normalised again only if straightening or cropping changed the pixels.
            let n = match norm {
                Some(n) if !changed => n,
                _ => analyse::normalize(&grey, r.w, r.h, dpi, paper),
            };
            // A page dark in places (a photo, a shaded box, the table or a hand beside a book's
            // page) loses what's there in black and white: kept as compact grey instead.
            if encode::dark_share(&n.data, r.w, r.h, dpi) > DARK_SHARE {
                class = ColourMode::Grey;
                if flatten_light {
                    illum::flatten_illumination(&mut r);
                    grey = r.grey();
                }
                let p = if flatten_light { raster::paper_level(&grey) } else { paper };
                grey_jpeg(&grey, r.w, r.h, dpi, p, COMPACT_GREY_DPI, 50)?
            } else {
                let ink = encode::threshold(&n.data, r.w, r.h, dpi);
                encode::bilevel(&ink, r.w, r.h, dpi)?
            }
        }
        ColourMode::Grey => {
            if flatten_light {
                illum::flatten_illumination(&mut r);
                grey = r.grey();
            }
            let p = if flatten_light { raster::paper_level(&grey) } else { paper };
            grey_jpeg(&grey, r.w, r.h, dpi, p, GREY_DPI, 65)?
        }
        ColourMode::Colour => {
            if flatten_light {
                illum::flatten_illumination(&mut r);
            }
            let (s, d) = if dpi > COLOUR_DPI + 1.0 {
                let k = COLOUR_DPI / dpi;
                (r.shrink(((r.w as f32 * k).round() as u32).max(1), ((r.h as f32 * k).round() as u32).max(1)), COLOUR_DPI)
            } else {
                (r, dpi)
            };
            encode::jpeg(&s.data, s.w, s.h, 3, d, 70)?
        }
    };
    Ok(Processed { image, class, blank, skew, cropped, rotate })
}

#[cfg(feature = "pdf")]
impl Processed {
    /// The page for a document (`reader_ops::edit::Op::InsertScans`).
    pub fn scan_page(&self) -> reader_ops::edit::ScanPage {
        use reader_ops::edit::{ScanColour, ScanEncoding};
        let i = &self.image;
        reader_ops::edit::ScanPage {
            encoding: match i.encoding {
                Encoding::Jpeg => ScanEncoding::Jpeg,
                Encoding::Jbig2 => ScanEncoding::Jbig2,
                Encoding::G4 => ScanEncoding::G4,
            },
            colour: match i.pixels {
                crate::Pixels::Rgb8 => ScanColour::Rgb,
                crate::Pixels::Grey8 => ScanColour::Grey,
                crate::Pixels::Bilevel => ScanColour::Bilevel,
            },
            width: i.width,
            height: i.height,
            dpi: i.dpi,
            rotate: self.rotate,
            data: reader_ops::pdf::Data::Bytes(i.data.clone().into()),
        }
    }
}

/// `grey` as a JPEG at `target` dpi at most, quality `q`: the paper whitened (nearly paper is
/// paper), smaller and cleaner to look at.
fn grey_jpeg(grey: &[u8], w: u32, h: u32, dpi: f32, paper: u8, target: f32, q: u8) -> Result<Encoded> {
    let white = (paper as u32 * 85 / 100) as u8;
    let mut g: Vec<u8> = grey.iter().map(|&v| if v >= white { 255 } else { ((v as u32 * 255) / paper as u32).min(255) as u8 }).collect();
    let (mut w, mut h, mut d) = (w, h, dpi);
    if dpi > target + 1.0 {
        let k = target / dpi;
        let s = Raster { w, h, ch: 1, data: g }.shrink(((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        (w, h, d, g) = (s.w, s.h, target, s.data);
    }
    encode::jpeg(&g, w, h, 1, d, q)
}

fn unchanged(page: &Page, r: &Raster, dpi: f32) -> Encoded {
    Encoded { encoding: Encoding::Jpeg, width: r.w, height: r.h, pixels: if r.ch == 3 { crate::Pixels::Rgb8 } else { crate::Pixels::Grey8 }, dpi, data: page.image.data.clone(), unchanged: true }
}

/// The paper's colour: the mean of pixels at the paper's grey level.
fn paper_rgb(r: &Raster, grey: &[u8], paper: u8) -> [u8; 3] {
    let (mut s, mut n) = ([0u64; 3], 0u64);
    for (i, &g) in grey.iter().enumerate().step_by(11) {
        if g >= paper.saturating_sub(4) {
            for (k, sum) in s.iter_mut().enumerate() {
                *sum += r.data[i * 3 + k] as u64;
            }
            n += 1;
        }
    }
    match (s[0].checked_div(n), s[1].checked_div(n), s[2].checked_div(n)) {
        (Some(r), Some(g), Some(b)) => [r as u8, g as u8, b as u8],
        _ => [paper; 3],
    }
}
