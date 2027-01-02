//! Pixels to work on: grey or RGB, 8 bits, rows packed.

use crate::{Error, ErrorKind, Format, Image, Pixels, Result};

/// The most pixels a page may have: 64 megapixels (8000 x 8000; A4 at 600 dpi is 35).
const MAX_PIXELS: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Raster {
    pub w: u32,
    pub h: u32,
    /// 1 (grey) or 3 (RGB).
    pub ch: u8,
    pub data: Vec<u8>,
}

impl Raster {
    pub fn decode(im: &Image) -> Result<Raster> {
        let bad = |what: &str| Error::new(ErrorKind::Failed, format!("a page's image can't be read ({what})"));
        // A page's size, checked before its pixels are made: A3 at 600 dpi is 70 megapixels' worth
        // of a scanner's largest; past `MAX_PIXELS` (one grey and several working copies made of
        // it) a page is refused, not decoded into gigabytes.
        let fits = |w: usize, h: usize| -> Result<()> {
            if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
                return Err(Error::new(ErrorKind::Failed, format!("a page's image is too large ({w} x {h} pixels)")));
            }
            Ok(())
        };
        let r = match im.format {
            Format::Jpeg => {
                use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
                let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&im.data[..]), DecoderOptions::default());
                d.decode_headers().map_err(|e| bad(&e.to_string()))?;
                let (w, h) = d.dimensions().ok_or_else(|| bad("no header"))?;
                fits(w, h)?;
                let grey = d.input_colorspace().is_some_and(|c| matches!(c, ColorSpace::Luma | ColorSpace::LumaA));
                let opts = DecoderOptions::default().jpeg_set_out_colorspace(if grey { ColorSpace::Luma } else { ColorSpace::RGB });
                let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&im.data[..]), opts);
                let data = d.decode().map_err(|e| bad(&e.to_string()))?;
                let info = d.info().ok_or_else(|| bad("no header"))?;
                Raster { w: info.width as u32, h: info.height as u32, ch: if grey { 1 } else { 3 }, data }
            }
            Format::Png => {
                let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(&im.data[..]), png::Limits { bytes: MAX_PIXELS * 4 });
                dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
                let mut rd = dec.read_info().map_err(|e| bad(&e.to_string()))?;
                fits(rd.info().width as usize, rd.info().height as usize)?;
                let mut buf = vec![0; rd.output_buffer_size().ok_or_else(|| bad("too large"))?];
                let info = rd.next_frame(&mut buf).map_err(|e| bad(&e.to_string()))?;
                buf.truncate(info.buffer_size());
                let (ch, data) = match info.color_type {
                    png::ColorType::Grayscale => (1, buf),
                    png::ColorType::GrayscaleAlpha => (1, buf.as_chunks::<2>().0.iter().map(|c| c[0]).collect()),
                    png::ColorType::Rgb => (3, buf),
                    png::ColorType::Rgba => (3, buf.as_chunks::<4>().0.iter().flat_map(|c| [c[0], c[1], c[2]]).collect()),
                    png::ColorType::Indexed => return Err(bad("indexed")),
                };
                Raster { w: info.width, h: info.height, ch, data }
            }
            Format::Raw(p) => {
                fits(im.width as usize, im.height as usize)?;
                let stride = p.row_bytes(im.width);
                if im.data.len() < stride * im.height as usize {
                    return Err(bad("short data"));
                }
                let data = match p {
                    Pixels::Grey8 | Pixels::Rgb8 => im.data[..stride * im.height as usize].to_vec(),
                    Pixels::Bilevel => {
                        let mut out = Vec::with_capacity((im.width * im.height) as usize);
                        for y in 0..im.height as usize {
                            let row = &im.data[y * stride..];
                            out.extend((0..im.width as usize).map(|x| if row[x / 8] >> (7 - x % 8) & 1 == 1 { 0 } else { 255 }));
                        }
                        out
                    }
                };
                Raster { w: im.width, h: im.height, ch: if p == Pixels::Rgb8 { 3 } else { 1 }, data }
            }
        };
        if r.w == 0 || r.h == 0 || r.data.len() != (r.w * r.h * r.ch as u32) as usize {
            return Err(bad("its size"));
        }
        Ok(r)
    }

    /// Luminance (Rec. 601).
    pub fn grey(&self) -> Vec<u8> {
        if self.ch == 1 {
            return self.data.clone();
        }
        self.data.as_chunks::<3>().0.iter().map(|p| ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8).collect()
    }

    /// Turned by `deg` about its centre (positive: what slopes down to the right becomes level),
    /// bilinear, the corners filled with `fill`.
    pub fn rotate(&self, deg: f32, fill: [u8; 3]) -> Raster {
        let (w, h, ch) = (self.w as usize, self.h as usize, self.ch as usize);
        let (s, c) = (deg.to_radians() as f64).sin_cos();
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let mut out = vec![0u8; self.data.len()];
        par_rows(&mut out, w * ch, |_| (), |_, y, row| {
            let dy = y as f64 + 0.5 - cy;
            // Source of (x, y): centre + R(deg) (p - centre), stepped along the row.
            let (mut sx, mut sy) = (cx + c * (0.5 - cx) - s * dy - 0.5, cy + s * (0.5 - cx) + c * dy - 0.5);
            for x in 0..w {
                let px = &mut row[x * ch..][..ch];
                if sx < -0.5 || sy < -0.5 || sx > w as f64 - 0.5 || sy > h as f64 - 0.5 {
                    px.copy_from_slice(&fill[..ch]);
                } else {
                    let (x0, y0) = (sx.floor().max(0.0) as usize, sy.floor().max(0.0) as usize);
                    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                    let (fx, fy) = ((sx - x0 as f64).clamp(0.0, 1.0), (sy - y0 as f64).clamp(0.0, 1.0));
                    for (k, out) in px.iter_mut().enumerate() {
                        let p = |xx: usize, yy: usize| self.data[(yy * w + xx) * ch + k] as f64;
                        let v = (p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx) * (1.0 - fy) + (p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy;
                        *out = v.round() as u8;
                    }
                }
                sx += c;
                sy += s;
            }
        });
        Raster { data: out, ..*self }
    }

    /// Turned `q` quarter turns clockwise.
    pub fn turn(self, q: u8) -> Raster {
        let (w, h, ch) = (self.w as usize, self.h as usize, self.ch as usize);
        if q.is_multiple_of(4) {
            return self;
        }
        let (nw, nh) = if q % 2 == 1 { (h, w) } else { (w, h) };
        let mut data = vec![0u8; self.data.len()];
        for y in 0..nh {
            for x in 0..nw {
                // The source pixel of (x, y) in the turned raster.
                let (sx, sy) = match q % 4 {
                    1 => (y, h - 1 - x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (w - 1 - y, x),
                };
                data[(y * nw + x) * ch..][..ch].copy_from_slice(&self.data[(sy * w + sx) * ch..][..ch]);
            }
        }
        Raster { w: nw as u32, h: nh as u32, ch: self.ch, data }
    }

    /// A `w` × `h` raster whose pixel (u, v) is this one's at the projective map `m` of it
    /// (bilinear; white past the edge), rows in parallel.
    pub fn warp(&self, w: u32, h: u32, m: &[f64; 8]) -> Raster {
        let (sw, sh, ch) = (self.w as usize, self.h as usize, self.ch as usize);
        let (w, h) = (w as usize, h as usize);
        let mut data = vec![255u8; w * h * ch];
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
        let rows = h.div_ceil(threads).max(1);
        std::thread::scope(|s| {
            for (band, out) in data.chunks_mut(rows * w * ch).enumerate() {
                s.spawn(move || {
                    for (r, row) in out.chunks_mut(w * ch).enumerate() {
                        let v = (band * rows + r) as f64 + 0.5;
                        for x in 0..w {
                            let u = x as f64 + 0.5;
                            let d = m[6] * u + m[7] * v + 1.0;
                            let sx = (m[0] * u + m[1] * v + m[2]) / d - 0.5;
                            let sy = (m[3] * u + m[4] * v + m[5]) / d - 0.5;
                            if !(sx >= -0.5 && sy >= -0.5 && sx <= sw as f64 - 0.5 && sy <= sh as f64 - 0.5) {
                                continue;
                            }
                            let (x0, y0) = (sx.floor().max(0.0) as usize, sy.floor().max(0.0) as usize);
                            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
                            let (fx, fy) = ((sx - x0 as f64).clamp(0.0, 1.0), (sy - y0 as f64).clamp(0.0, 1.0));
                            for k in 0..ch {
                                let p = |xx: usize, yy: usize| self.data[(yy * sw + xx) * ch + k] as f64;
                                let val = (p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx) * (1.0 - fy) + (p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy;
                                row[x * ch + k] = val.round() as u8;
                            }
                        }
                    }
                });
            }
        });
        Raster { w: w as u32, h: h as u32, ch: self.ch, data }
    }

    /// The part `x0..x1, y0..y1`.
    pub fn crop(&self, [x0, y0, x1, y1]: [u32; 4]) -> Raster {
        let ch = self.ch as usize;
        let (w, nw) = (self.w as usize, (x1 - x0) as usize);
        let mut data = Vec::with_capacity(nw * (y1 - y0) as usize * ch);
        for y in y0..y1 {
            let start = (y as usize * w + x0 as usize) * ch;
            data.extend_from_slice(&self.data[start..start + nw * ch]);
        }
        Raster { w: x1 - x0, h: y1 - y0, ch: self.ch, data }
    }

    /// Scaled down to `nw` × `nh`, each new pixel the mean of the area it covers.
    pub fn shrink(&self, nw: u32, nh: u32) -> Raster {
        let ch = self.ch as usize;
        let cols = spans(self.w, nw);
        let rows = spans(self.h, nh);
        // Each output row the weighted sum of its input rows, then of its columns: one row's sums
        // at a time (a page's all at once is 64 MB for colour A4 at 300 dpi).
        let w = self.w as usize;
        let mut out = vec![0u8; nw as usize * nh as usize * ch];
        par_rows(&mut out, nw as usize * ch, |_| vec![0f32; w * ch], |src, oy, out| {
            src.fill(0.0);
            for &(iy, wt) in &rows[oy] {
                let row = &self.data[iy * w * ch..][..w * ch];
                for (d, &s) in src.iter_mut().zip(row) {
                    *d += s as f32 * wt;
                }
            }
            for (ox, c) in cols.iter().enumerate() {
                for k in 0..ch {
                    let v: f32 = c.iter().map(|&(ix, wt)| src[ix * ch + k] * wt).sum();
                    out[ox * ch + k] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        });
        Raster { w: nw, h: nh, ch: self.ch, data: out }
    }
}

/// `f(state, y, row)` for each `row_len`-long row of `data`, in a band of rows a thread (up to 8,
/// as [`Raster::warp`]; inline where there's one, as on wasm32), each band's state from
/// `init(first row)`. A row depends only on its index, so the bytes don't depend on the threads.
/// At A4 300 dpi on 8 threads: rotate -61 ms, shrink -15 ms, a whole raw page 1.5-2.7x.
pub(crate) fn par_rows<S>(data: &mut [u8], row_len: usize, init: impl Fn(usize) -> S + Sync, f: impl Fn(&mut S, usize, &mut [u8]) + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let band = (data.len() / row_len.max(1)).div_ceil(threads).max(1);
    let run = |i: usize, rows: &mut [u8]| {
        let mut s = init(i * band);
        rows.chunks_mut(row_len.max(1)).enumerate().for_each(|(r, row)| f(&mut s, i * band + r, row));
    };
    if threads == 1 {
        return run(0, data);
    }
    std::thread::scope(|s| {
        for (i, rows) in data.chunks_mut(band * row_len.max(1)).enumerate() {
            s.spawn(move || run(i, rows));
        }
    });
}

/// For each of `n` output cells over `len` inputs: the inputs it covers and their weights.
fn spans(len: u32, n: u32) -> Vec<Vec<(usize, f32)>> {
    let k = len as f64 / n as f64;
    (0..n)
        .map(|o| {
            let (a, b) = (o as f64 * k, (o as f64 + 1.0) * k);
            let mut v = Vec::new();
            let mut i = a.floor() as usize;
            while (i as f64) < b && i < len as usize {
                let cover = (b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0);
                if cover > 0.0 {
                    v.push((i, (cover / k) as f32));
                }
                i += 1;
            }
            v
        })
        .collect()
}

/// The paper's grey level: the 95th percentile of a sample.
pub(crate) fn paper_level(grey: &[u8]) -> u8 {
    let mut hist = [0u32; 256];
    for &v in grey.iter().step_by(7) {
        hist[v as usize] += 1;
    }
    let total: u32 = hist.iter().sum();
    let mut acc = 0;
    for (v, &n) in hist.iter().enumerate().rev() {
        acc += n;
        if acc * 20 >= total {
            return (v as u8).max(64);
        }
    }
    255
}
