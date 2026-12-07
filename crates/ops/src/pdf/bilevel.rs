//! Bi-level images re-encoded losslessly: JBIG2 (a generic region, no globals) or CCITT G4,
//! whichever is smaller. Flate spends a lot on a page of black and white, which these two codecs
//! are built for: a 17-page scan's copy went from 0.938 of the file to 0.370.
//!
//! Never lossy JBIG2. Its symbol substitution can swap one character for another (Xerox's copiers
//! turned 6s into 8s in 2013) and Germany's BSI TR-03138 rules it out for scans that must stay
//! faithful, so the encoder is asked for its lossless configuration, which turns symbol mode,
//! refinement and duplicate-line removal off, and it is built without the symbol-dictionary
//! feature at all (reader-ops' Cargo.toml).
//!
//! The samples are preserved exactly, each bit as the stream held it, so the image's colour space,
//! its /Decode array and /ImageMask keep whatever they meant and the page draws as it did. Both
//! codecs deliver a black pixel as a 0 sample, which is what Flate held for it.

use super::obj::{Dict, Obj};
use std::io::Read;
use std::sync::{Condvar, Mutex};

/// A re-encoded image: the filter to name, its parameters, and the bytes.
pub(crate) struct Reencoded {
    pub filter: &'static [u8],
    pub parms: Option<Dict>,
    pub data: Vec<u8>,
}

/// How much of the byte-a-pixel buffer JBIG2 needs may be in hand at once, over all the streams a
/// save is compressing in parallel. 64 MB lets a dozen 5-megapixel pages encode together while
/// keeping the save's peak where it is; a worker waits for its turn rather than going without, so
/// the same file always comes out the same.
const INK_BUDGET: u64 = 64 << 20;

/// An image this big or bigger is encoded as G4 alone, a row at a time: JBIG2 wants a byte a
/// pixel, and a 1,188 dpi map sheet is 720 megapixels. 48 MB of it is enough for a 600 dpi A4.
const JBIG2_MAX_PIXELS: u64 = 48 << 20;

/// The widest image re-encoded: `reencode` sizes its row buffers from the header before a byte of
/// the stream is read, which for a crafted /Width 2000000000 was gigabytes. 2^20 pixels is a
/// 1,200 dpi image 74 feet wide.
const MAX_WIDTH: i64 = 1 << 20;

struct Budget {
    free: Mutex<u64>,
    wake: Condvar,
}

/// Gives the bytes back when it's dropped.
struct Taken<'a>(&'a Budget, u64);

impl Budget {
    /// Waits until `n` bytes are free and takes them. More than the whole budget waits for all of
    /// it, so one big image still gets through, alone.
    fn take(&self, n: u64) -> Taken<'_> {
        let want = n.min(INK_BUDGET);
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        while *free < want {
            free = self.wake.wait(free).unwrap_or_else(|e| e.into_inner());
        }
        *free -= want;
        Taken(self, want)
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(|e| e.into_inner()) += self.1;
        self.0.wake.notify_all();
    }
}

static INK: Budget = Budget { free: Mutex::new(INK_BUDGET), wake: Condvar::new() };

/// A stream's size as a bi-level image, when it is one this can re-encode: one sample a pixel at
/// one bit, and no predictor in the way (an unpredicted Flate stream, or none at all).
///
/// The colour space only has to say how many samples a pixel holds, since the samples themselves
/// are kept: a name for grey, or an indexed space, which is one. Anything else is left alone.
pub(crate) fn size(d: &Dict) -> Option<(u32, u32)> {
    if d.name(b"Subtype") != Some(b"Image") {
        return None;
    }
    let num = |k: &[u8]| d.get(k).and_then(|v| v.as_f64()).map(|v| v as i64);
    let mask = matches!(d.get(b"ImageMask"), Some(Obj::Bool(true)));
    if !mask && num(b"BitsPerComponent") != Some(1) {
        return None;
    }
    let one_sample = mask
        || match d.get(b"ColorSpace") {
            Some(Obj::Name(n)) => matches!(n.as_slice(), b"DeviceGray" | b"CalGray" | b"G"),
            Some(Obj::Array(a)) => matches!(a.first().and_then(|o| o.as_name()), Some(b"Indexed") | Some(b"I")),
            _ => false,
        };
    if !one_sample {
        return None;
    }
    // A predictor would have to be undone first; those streams stay as they are for now.
    let predictor = match d.get(b"DecodeParms") {
        None | Some(Obj::Null) => Some(1),
        Some(Obj::Dict(p)) => p.get(b"Predictor").map_or(Some(1), |v| v.as_f64().map(|v| v as i64)),
        Some(Obj::Array(a)) if a.len() == 1 => match &a[0] {
            Obj::Null => Some(1),
            Obj::Dict(p) => p.get(b"Predictor").map_or(Some(1), |v| v.as_f64().map(|v| v as i64)),
            _ => None,
        },
        _ => None,
    };
    if predictor != Some(1) {
        return None;
    }
    let (w, h) = (num(b"Width")?, num(b"Height")?);
    (w > 0 && h > 0 && w <= MAX_WIDTH && h <= u32::MAX as i64).then_some((w as u32, h as u32))
}

/// `stored` (Flate-compressed when `flate`) re-encoded, or none when neither codec is smaller.
pub(crate) fn reencode(stored: &[u8], flate: bool, w: u32, h: u32) -> Option<Reencoded> {
    let row_bytes = (w as usize).div_ceil(8);
    let pixels = w as u64 * h as u64;
    // A byte a pixel for JBIG2, and only for an image whose buffer is worth holding.
    let mut ink_all = (pixels <= JBIG2_MAX_PIXELS).then(Vec::<u8>::new);
    let _taken = ink_all.is_some().then(|| INK.take(pixels));
    if let Some(v) = &mut ink_all {
        v.try_reserve_exact(pixels as usize).ok()?;
    }
    let mut g4 = fax::encoder::Encoder::new(fax::VecWriter::new());
    let mut row = vec![0u8; row_bytes];
    let mut ink = vec![0u8; w as usize];
    let mut src: Box<dyn Read> = if flate { Box::new(flate2::read::ZlibDecoder::new(stored)) } else { Box::new(stored) };
    for _ in 0..h {
        src.read_exact(&mut row).ok()?;
        for x in 0..w as usize {
            // A 0 sample is what Flate held for a black pixel, and what both codecs deliver for one.
            ink[x] = u8::from(row[x / 8] >> (7 - x % 8) & 1 == 0);
        }
        g4.encode_line(ink.iter().map(|&b| if b == 1 { fax::Color::Black } else { fax::Color::White }), w).ok()?;
        if let Some(v) = &mut ink_all {
            v.extend_from_slice(&ink);
        }
    }
    let g4 = match g4.finish() {
        Ok(w) => w.finish(),
        Err(never) => match never {},
    };
    // A generic region carries no symbol dictionary, so there is nothing for /JBIG2Globals to
    // point at; were the encoder ever to produce one, dropping it would make the image undecodable,
    // so G4 takes over instead.
    let jb = ink_all
        .and_then(|ink| jbig2enc_rust::encode_single_image_lossless(&ink, w, h, true).ok())
        .filter(|r| r.global_data.as_ref().is_none_or(|g| g.is_empty()))
        .map(|r| r.page_data);
    let best = match jb {
        Some(jb) if jb.len() <= g4.len() => Reencoded { filter: b"JBIG2Decode", parms: None, data: jb },
        _ => {
            let mut p = Dict::new();
            p.set("K", Obj::Int(-1));
            p.set("Columns", Obj::Int(w as i64));
            p.set("Rows", Obj::Int(h as i64));
            Reencoded { filter: b"CCITTFaxDecode", parms: Some(p), data: g4 }
        }
    };
    (best.data.len() + 16 < stored.len()).then_some(best)
}
