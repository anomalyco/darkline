//! Pages encoded as a PDF holds them: black and white as lossless JBIG2 (generic region) or CCITT
//! G4, whichever is smaller; grey and colour as JPEG.
//!
//! Never lossy JBIG2: its symbol substitution can swap one character for another (Xerox's
//! copiers turned 6s into 8s in 2013), and Germany's BSI TR-03138 rules it out for scans that
//! must stay faithful. The encoder is built without its symbol-dictionary feature.

use crate::{Error, ErrorKind, Pixels, Result};

/// How a page's image is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// `DCTDecode`.
    Jpeg,
    /// `JBIG2Decode`, a generic region (no globals), lossless.
    Jbig2,
    /// `CCITTFaxDecode`, `K -1`.
    G4,
}

/// A page's image, encoded.
#[derive(Clone, PartialEq)]
pub struct Encoded {
    pub encoding: Encoding,
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    pub dpi: f32,
    pub data: Vec<u8>,
    /// The scanner's own bytes, unchanged.
    pub unchanged: bool,
}

impl std::fmt::Debug for Encoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Encoded({:?} {:?} {}x{} @{} dpi, {} bytes{})", self.encoding, self.pixels, self.width, self.height, self.dpi, self.data.len(), if self.unchanged { ", unchanged" } else { "" })
    }
}

pub(crate) fn jpeg(data: &[u8], w: u32, h: u32, ch: u8, dpi: f32, quality: u8) -> Result<Encoded> {
    let mut out = Vec::new();
    let mut e = jpeg_encoder::Encoder::new(&mut out, quality);
    e.set_optimized_huffman_tables(true);
    e.set_density(jpeg_encoder::Density::Inch { x: dpi.round() as u16, y: dpi.round() as u16 });
    let ty = if ch == 1 { jpeg_encoder::ColorType::Luma } else { jpeg_encoder::ColorType::Rgb };
    e.encode(data, w as u16, h as u16, ty).map_err(|e| Error::new(ErrorKind::Failed, format!("JPEG: {e}")))?;
    Ok(Encoded { encoding: Encoding::Jpeg, width: w, height: h, pixels: if ch == 1 { Pixels::Grey8 } else { Pixels::Rgb8 }, dpi, data: out, unchanged: false })
}

/// `ink` (one byte a pixel, 1 black) as lossless JBIG2 or G4, whichever is smaller.
pub(crate) fn bilevel(ink: &[u8], w: u32, h: u32, dpi: f32) -> Result<Encoded> {
    let jb = jbig2enc_rust::encode_single_image_lossless(ink, w, h, true).map(|r| r.page_data).map_err(|e| Error::new(ErrorKind::Failed, format!("JBIG2: {e}")));
    let g4 = g4(ink, w, h);
    let (encoding, data) = match jb {
        Ok(jb) if jb.len() <= g4.len() => (Encoding::Jbig2, jb),
        _ => (Encoding::G4, g4),
    };
    Ok(Encoded { encoding, width: w, height: h, pixels: Pixels::Bilevel, dpi, data, unchanged: false })
}

pub(crate) fn g4(ink: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut e = fax::encoder::Encoder::new(fax::VecWriter::new());
    for row in ink.chunks_exact(w as usize).take(h as usize) {
        let _ = e.encode_line(row.iter().map(|&b| if b == 1 { fax::Color::Black } else { fax::Color::White }), w);
    }
    match e.finish() {
        Ok(wr) => wr.finish(),
        Err(never) => match never {},
    }
}

/// Black and white from the normalised grey (see [`super::analyse::normalize`]): softened a little,
/// then each pixel against its neighbourhood (Sauvola, a third of an inch around it), lone specks
/// dropped. One byte a pixel, 1 black.
///
/// A phone's page of a book is light ink on uneven paper: one threshold for the page (Otsu, as
/// before) broke its thin strokes and lost light words (OCR found 77% of the words grey has, on
/// the owner's pages; 94.5% now, at 24 KB a page against 20; clean pages read as before).
pub(crate) fn threshold(norm: &[u8], w: u32, h: u32, dpi: f32) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let mut ink = sauvola(&smooth(norm, wu, hu), wu, hu, ((dpi / 6.0).round() as usize).max(4), 0.08);
    // A black pixel with no black neighbour is a speck.
    for y in 0..hu {
        for x in 0..wu {
            if ink[y * wu + x] == 0 {
                continue;
            }
            let lonely = (y.saturating_sub(1)..(y + 2).min(hu)).all(|yy| (x.saturating_sub(1)..(x + 2).min(wu)).all(|xx| (xx == x && yy == y) || ink[yy * wu + xx] == 0));
            if lonely {
                ink[y * wu + x] = 0;
            }
        }
    }
    ink
}

/// A 3x3 binomial blur (1 2 1): the paper's grain and the camera's noise softened before the local
/// threshold, strokes kept.
fn smooth(g: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut tmp = vec![0u16; w * h];
    for y in 0..h {
        let r = &g[y * w..(y + 1) * w];
        for x in 0..w {
            tmp[y * w + x] = r[x.saturating_sub(1)] as u16 + 2 * r[x] as u16 + r[(x + 1).min(w - 1)] as u16;
        }
    }
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let (up, dn) = (y.saturating_sub(1), (y + 1).min(h - 1));
        for x in 0..w {
            out[y * w + x] = ((tmp[up * w + x] + 2 * tmp[y * w + x] + tmp[dn * w + x] + 8) / 16) as u8;
        }
    }
    out
}

/// Sauvola's threshold: ink where a pixel is darker than its neighbourhood's mean m by a share that
/// grows as the neighbourhood is flat (T = m (1 + k (s / 128 - 1)), s its deviation): a light
/// stroke beside dark ones stays, the paper's faint show-through doesn't. `r`: the window's half
/// side. One byte a pixel, 1 black.
fn sauvola(g: &[u8], w: usize, h: usize, r: usize, k: f64) -> Vec<u8> {
    // Each band of rows slides per-column sums of the window's rows [lo, hi) down, then sums along
    // the row: the same integers as two page-sized integral images, without their 131 MB of peak
    // memory at A4 300 dpi. Bands in parallel: -22 to -26 ms on 8 threads.
    let mut ink = vec![0u8; w * h];
    let band = |y: usize| (vec![[0i64; 2]; w], vec![[0i64; 2]; w + 1], y.saturating_sub(r), y.saturating_sub(r));
    super::raster::par_rows(&mut ink, w, band, |(c, p, lo, hi), y, ink| {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        let mut add = |row: usize, s: i64| {
            for (c, &v) in c.iter_mut().zip(&g[row * w..][..w]) {
                let v = v as i64;
                *c = [c[0] + s * v, c[1] + s * v * v];
            }
        };
        for row in *hi..y1 {
            add(row, 1);
        }
        for row in *lo..y0 {
            add(row, -1);
        }
        (*lo, *hi) = (y0, y1);
        for x in 0..w {
            p[x + 1] = [p[x][0] + c[x][0], p[x][1] + c[x][1]];
        }
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let n = ((y1 - y0) * (x1 - x0)) as f64;
            let m = (p[x1][0] - p[x0][0]) as f64 / n;
            let sd = ((p[x1][1] - p[x0][1]) as f64 / n - m * m).max(0.0).sqrt();
            ink[x] = ((g[y * w + x] as f64) < m * (1.0 + k * (sd / 128.0 - 1.0))) as u8;
        }
    });
    ink
}

/// The share of the page dark at a glance: blocks a 25th of an inch whose mean is under mid-grey.
/// Text averages light at that scale; a photo, a shaded box, a table or a hand under the page
/// doesn't, and black and white makes those blobs and loses what's in them.
pub(crate) fn dark_share(norm: &[u8], w: u32, h: u32, dpi: f32) -> f32 {
    let (wu, hu) = (w as usize, h as usize);
    let b = ((dpi / 25.0).round() as usize).max(4);
    let (mut dark, mut n) = (0usize, 0usize);
    for by in (0..hu).step_by(b) {
        for bx in (0..wu).step_by(b) {
            let (mut s, mut c) = (0u64, 0u64);
            for y in by..(by + b).min(hu) {
                for &v in &norm[y * wu + bx..y * wu + (bx + b).min(wu)] {
                    s += v as u64;
                    c += 1;
                }
            }
            dark += (s < 128 * c) as usize;
            n += 1;
        }
    }
    dark as f32 / n.max(1) as f32
}

pub(crate) fn otsu(hist: &[u32; 256]) -> u8 {
    let total: f64 = hist.iter().map(|&n| n as f64).sum();
    let sum: f64 = hist.iter().enumerate().map(|(i, &n)| i as f64 * n as f64).sum();
    let (mut wb, mut sb, mut best, mut t) = (0.0, 0.0, 0.0, 128u8);
    for (i, &n) in hist.iter().enumerate() {
        wb += n as f64;
        if wb == 0.0 {
            continue;
        }
        let wf = total - wb;
        if wf == 0.0 {
            break;
        }
        sb += i as f64 * n as f64;
        let (mb, mf) = (sb / wb, (sum - sb) / wf);
        let between = wb * wf * (mb - mf).powi(2);
        if between > best {
            best = between;
            t = i as u8;
        }
    }
    t.saturating_add(1)
}
