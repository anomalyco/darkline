//! Camera RAW files: the embedded JPEG preview and the EXIF capture settings.
//!
//! TIFF-based RAW (NEF, ARW, CR2, DNG, ORF, RW2, PEF, SRW, 3FR, IIQ, MOS, KDC) is a TIFF whose
//! IFDs hold the CFA data and one or more JPEG previews; Fujifilm RAF and Canon CR3 wrap their
//! previews in their own containers. Every current camera writes a full-resolution JPEG preview
//! (or close to it), so reading the largest preview is the fast path: no demosaic, no colour
//! matrix, and the pixels are the camera's own rendering. Decoding the CFA itself is deferred
//! (docs/plans.md).

use reader_core::{Error, ErrorKind, Result};

/// Capture settings read from the EXIF IFD.
#[derive(Clone, Debug, Default)]
pub struct RawMeta {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub software: Option<String>,
    pub date: Option<String>,
    pub orientation: u16,
    pub iso: Option<u32>,
    /// Seconds.
    pub exposure: Option<f64>,
    pub f_number: Option<f64>,
    pub focal_length: Option<f64>,
    pub raw_width: Option<u32>,
    pub raw_height: Option<u32>,
    pub raw_bits: Option<u16>,
    pub raw_compression: Option<u16>,
}

/// The largest JPEG preview a RAW file carries, with the camera's metadata.
#[derive(Clone, Debug)]
pub struct Raw {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The file's recorded resolution, when it has one.
    pub dpi: Option<f64>,
    pub meta: RawMeta,
    /// `nef`, `arw`, `cr2`, `cr3`, `raf`, `dng`, `orf`, `rw2`, `pef`, `srw`, `3fr`, `iiq` or `raw`.
    pub format: &'static str,
}

/// Whether `b` looks like a camera RAW: a TIFF header (II*\0 or MM\0*), a Fujifilm RAF header or
/// a Canon CR3 (ISO BMFF `ftyp` with the `crx ` brand).
pub fn is_raw(b: &[u8]) -> bool {
    if b.len() >= 8 && (b.starts_with(b"II*\0") || b.starts_with(b"MM\0*")) {
        return true;
    }
    if b.starts_with(b"FUJIFILMCCD-RAW") {
        return true;
    }
    b.len() >= 12 && &b[4..8] == b"ftyp" && (&b[8..12] == b"crx " || &b[8..12] == b"crx\0")
}

struct Tiff<'a> {
    b: &'a [u8],
    le: bool,
}

impl<'a> Tiff<'a> {
    fn u16(&self, o: usize) -> Option<u16> {
        let s = self.b.get(o..o + 2)?;
        Some(if self.le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
    }
    fn u32(&self, o: usize) -> Option<u32> {
        let s = self.b.get(o..o + 4)?;
        Some(if self.le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) })
    }
}

#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// Offset of the value bytes (inline when they fit in 4).
    at: usize,
    size: usize,
}

fn type_size(typ: u16) -> usize {
    match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 1,
    }
}

fn read_ifd(t: &Tiff, off: usize) -> Option<(Vec<Entry>, u32)> {
    let n = t.u16(off)? as usize;
    if n == 0 || n > 4096 {
        return None;
    }
    let end = off.checked_add(2 + n * 12)?;
    if end > t.b.len() {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let p = off + 2 + i * 12;
        let tag = t.u16(p)?;
        let typ = t.u16(p + 2)?;
        let count = t.u32(p + 4)?;
        let size = type_size(typ).saturating_mul(count as usize);
        let at = if size <= 4 { p + 8 } else { t.u32(p + 8)? as usize };
        out.push(Entry { tag, typ, count, at, size });
    }
    let next = t.u32(end)?;
    Some((out, next))
}

impl Entry {
    fn bytes<'a>(&self, t: &Tiff<'a>) -> Option<&'a [u8]> {
        t.b.get(self.at..self.at.checked_add(self.size)?)
    }
    fn uint(&self, t: &Tiff) -> Option<u32> {
        match self.typ {
            1 | 7 => self.bytes(t)?.first().map(|&v| v as u32),
            3 => t.u16(self.at).map(|v| v as u32),
            4 | 13 => t.u32(self.at),
            _ => None,
        }
    }
    fn uint_at(&self, t: &Tiff, i: usize) -> Option<u32> {
        match self.typ {
            3 => t.u16(self.at + i * 2).map(|v| v as u32),
            4 => t.u32(self.at + i * 4),
            _ => None,
        }
    }
    fn rational(&self, t: &Tiff) -> Option<f64> {
        let n = t.u32(self.at)? as f64;
        let d = t.u32(self.at + 4)? as f64;
        (d != 0.0).then_some(n / d)
    }
    fn text(&self, t: &Tiff) -> Option<String> {
        let b = self.bytes(t)?;
        let s = b.split(|&c| c == 0).next().unwrap_or(b);
        let s = String::from_utf8_lossy(s).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn find(entries: &[Entry], tag: u16) -> Option<&Entry> {
    entries.iter().find(|e| e.tag == tag)
}

fn text_of(t: &Tiff, entries: &[Entry], tag: u16) -> Option<String> {
    find(entries, tag).and_then(|e| e.text(t))
}

fn uint_of(t: &Tiff, entries: &[Entry], tag: u16) -> Option<u32> {
    find(entries, tag).and_then(|e| e.uint(t))
}

fn rational_of(t: &Tiff, entries: &[Entry], tag: u16) -> Option<f64> {
    find(entries, tag).and_then(|e| e.rational(t))
}

/// The JPEG's pixel size from its SOF marker.
fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0xD8 || (0xD0..=0xD7).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 {
            return None;
        }
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) && i + 9 <= b.len() {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        if m == 0xDA {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn has_eoi(b: &[u8]) -> bool {
    b.len() >= 4 && b[b.len() - 2..] == [0xFF, 0xD9]
}

/// The largest complete JPEG in `bytes`: the fallback for containers whose previews aren't in
/// TIFF IFDs (RAF, CR3) and for TIFFs whose preview tags are unusual.
fn scan_largest_jpeg(bytes: &[u8]) -> Option<(u32, u32, usize, usize)> {
    let mut best: Option<(u32, u32, usize, usize)> = None;
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF {
            let rest = &bytes[i..];
            if let Some((w, h)) = jpeg_size(rest)
                && let Some(end) = rest.windows(2).rposition(|p| p == [0xFF, 0xD9])
            {
                let len = end + 2;
                if best.is_none_or(|(bw, bh, _, _)| (w as u64 * h as u64) > (bw as u64 * bh as u64)) {
                    best = Some((w, h, i, len));
                }
            }
        }
        i += 1;
    }
    best
}

/// The EXIF APP1 segment of a JPEG, parsed as the TIFF structure it carries.
fn exif_meta(jpeg: &[u8]) -> RawMeta {
    let mut meta = RawMeta::default();
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return meta;
    }
    let mut i = 2;
    while i + 4 <= jpeg.len() {
        if jpeg[i] != 0xFF {
            break;
        }
        let m = jpeg[i + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        if len < 2 || i + 2 + len > jpeg.len() {
            break;
        }
        if m == 0xE1 && jpeg[i + 4..].starts_with(b"Exif\0\0") {
            let tiff = &jpeg[i + 10..i + 2 + len];
            if tiff.len() >= 8 && (tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*")) {
                let t = Tiff { b: tiff, le: tiff.starts_with(b"II") };
                let mut queue = Vec::new();
                if let Some(first) = t.u32(4) {
                    queue.push(first as usize);
                }
                let mut seen = std::collections::HashSet::new();
                while let Some(off) = queue.pop() {
                    if off == 0 || off >= tiff.len() || !seen.insert(off) || seen.len() > 16 {
                        continue;
                    }
                    let Some((entries, next)) = read_ifd(&t, off) else { continue };
                    if next != 0 {
                        queue.push(next as usize);
                    }
                    if let Some(exif) = uint_of(&t, &entries, 0x8769) {
                        queue.push(exif as usize);
                    }
                    meta.make = meta.make.take().or_else(|| text_of(&t, &entries, 0x010F));
                    meta.model = meta.model.take().or_else(|| text_of(&t, &entries, 0x0110));
                    meta.software = meta.software.take().or_else(|| text_of(&t, &entries, 0x0131));
                    meta.date = meta.date.take().or_else(|| text_of(&t, &entries, 0x9003)).or_else(|| text_of(&t, &entries, 0x0132));
                    meta.lens = meta.lens.take().or_else(|| text_of(&t, &entries, 0xA434));
                    if meta.orientation == 0 {
                        meta.orientation = uint_of(&t, &entries, 0x0112).unwrap_or(0) as u16;
                    }
                    meta.iso = meta.iso.or_else(|| uint_of(&t, &entries, 0x8827));
                    meta.exposure = meta.exposure.or_else(|| rational_of(&t, &entries, 0x829A));
                    meta.f_number = meta.f_number.or_else(|| rational_of(&t, &entries, 0x829D));
                    meta.focal_length = meta.focal_length.or_else(|| rational_of(&t, &entries, 0x920A));
                }
            }
            break;
        }
        i += 2 + len;
    }
    meta
}

fn format_from_make(meta: &RawMeta) -> &'static str {
    let m = format!("{} {}", meta.make.as_deref().unwrap_or(""), meta.model.as_deref().unwrap_or("")).to_ascii_uppercase();
    if m.contains("NIKON") {
        "nef"
    } else if m.contains("SONY") {
        "arw"
    } else if m.contains("CANON") {
        "cr2"
    } else if m.contains("FUJIFILM") {
        "raf"
    } else if m.contains("OLYMPUS") || m.contains("OM DIGITAL") {
        "orf"
    } else if m.contains("PANASONIC") {
        "rw2"
    } else if m.contains("PENTAX") || m.contains("RICOH") {
        "pef"
    } else if m.contains("SAMSUNG") {
        "srw"
    } else if m.contains("HASSELBLAD") {
        "3fr"
    } else if m.contains("PHASE ONE") {
        "iiq"
    } else if m.contains("LEICA") {
        "dng"
    } else {
        "raw"
    }
}

/// Read a RAW file's largest embedded JPEG preview and its metadata.
pub fn decode(bytes: &[u8]) -> Result<Raw> {
    if !is_raw(bytes) {
        return Err(Error::new(ErrorKind::InvalidArgument, "not a camera RAW file"));
    }
    let mut meta = RawMeta::default();
    let mut dpi: Option<f64> = None;
    let mut xres: Option<f64> = None;
    let mut yres: Option<f64> = None;
    let mut unit: u16 = 2;
    let mut candidates: Vec<(u32, u32)> = Vec::new();
    let mut format: Option<&'static str> = None;
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        format = Some("raf");
        // The RAF header: JPEG preview offset and length at 0x54 and 0x58 (big-endian).
        if bytes.len() >= 0x5C {
            let off = u32::from_be_bytes([bytes[0x54], bytes[0x55], bytes[0x56], bytes[0x57]]) as usize;
            let len = u32::from_be_bytes([bytes[0x58], bytes[0x59], bytes[0x5A], bytes[0x5B]]) as usize;
            candidates.push((off as u32, len as u32));
        }
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        format = Some("cr3");
    } else {
        let le = bytes.starts_with(b"II");
        let t = Tiff { b: bytes, le };
        let mut seen = std::collections::HashSet::new();
        let mut queue: Vec<usize> = Vec::new();
        if let Some(first) = t.u32(4) {
            queue.push(first as usize);
        }
        while let Some(off) = queue.pop() {
            if off == 0 || off >= bytes.len() || !seen.insert(off) || seen.len() > 64 {
                continue;
            }
            let Some((entries, next)) = read_ifd(&t, off) else { continue };
            if next != 0 {
                queue.push(next as usize);
            }
            if let Some(e) = find(&entries, 0x014A) {
                for i in 0..e.count.min(16) as usize {
                    if let Some(sub) = e.uint_at(&t, i) {
                        queue.push(sub as usize);
                    }
                }
            }
            if let Some(exif) = find(&entries, 0x8769).and_then(|e| e.uint(&t)) {
                queue.push(exif as usize);
            }
            meta.make = meta.make.take().or_else(|| text_of(&t, &entries, 0x010F));
            meta.model = meta.model.take().or_else(|| text_of(&t, &entries, 0x0110));
            meta.software = meta.software.take().or_else(|| text_of(&t, &entries, 0x0131));
            meta.date = meta.date.take().or_else(|| text_of(&t, &entries, 0x9003)).or_else(|| text_of(&t, &entries, 0x0132));
            meta.lens = meta.lens.take().or_else(|| text_of(&t, &entries, 0xA434));
            if meta.orientation == 0 {
                meta.orientation = uint_of(&t, &entries, 0x0112).unwrap_or(0) as u16;
            }
            xres = xres.or_else(|| rational_of(&t, &entries, 0x011A));
            yres = yres.or_else(|| rational_of(&t, &entries, 0x011B));
            unit = uint_of(&t, &entries, 0x0128).map(|v| v as u16).unwrap_or(unit);
            meta.iso = meta.iso.or_else(|| uint_of(&t, &entries, 0x8827));
            meta.exposure = meta.exposure.or_else(|| rational_of(&t, &entries, 0x829A));
            meta.f_number = meta.f_number.or_else(|| rational_of(&t, &entries, 0x829D));
            meta.focal_length = meta.focal_length.or_else(|| rational_of(&t, &entries, 0x920A));
            // A CFA SubIFD: the raw sensor data (not a preview).
            if find(&entries, 0x0106).and_then(|e| e.uint(&t)) == Some(32803) && meta.raw_width.is_none() {
                meta.raw_width = uint_of(&t, &entries, 0x0100);
                meta.raw_height = uint_of(&t, &entries, 0x0101);
                meta.raw_bits = uint_of(&t, &entries, 0x0102).map(|v| v as u16);
                meta.raw_compression = uint_of(&t, &entries, 0x0103).map(|v| v as u16);
            }
            // JPEG previews: JPEGInterchangeFormat/Length, or JPEG-compressed strips.
            if let (Some(o), Some(l)) = (find(&entries, 0x0201).and_then(|e| e.uint(&t)), find(&entries, 0x0202).and_then(|e| e.uint(&t))) {
                candidates.push((o, l));
            }
            let comp = find(&entries, 0x0103).and_then(|e| e.uint(&t)).unwrap_or(1);
            if matches!(comp, 6 | 7)
                && let (Some(offs), Some(counts)) = (find(&entries, 0x0111), find(&entries, 0x0117))
            {
                let n = offs.count.min(counts.count).min(64) as usize;
                let mut start = None;
                let mut total = 0usize;
                let mut contiguous = true;
                for i in 0..n {
                    let (Some(o), Some(c)) = (offs.uint_at(&t, i), counts.uint_at(&t, i)) else { continue };
                    match start {
                        None => start = Some(o as usize),
                        Some(s) if s + total == o as usize => {}
                        Some(_) => contiguous = false,
                    }
                    total += c as usize;
                }
                if let Some(s) = start
                    && contiguous
                {
                    candidates.push((s as u32, total as u32));
                }
            }
        }
    }
    let mut best: Option<(u32, u32, usize, usize)> = None;
    for (o, l) in candidates {
        let (o, l) = (o as usize, l as usize);
        let Some(slice) = bytes.get(o..o.saturating_add(l)) else { continue };
        let Some((w, h)) = jpeg_size(slice) else { continue };
        if best.is_none_or(|(bw, bh, _, _)| (w as u64 * h as u64) > (bw as u64 * bh as u64)) {
            best = Some((w, h, o, l));
        }
    }
    if best.is_none() {
        best = scan_largest_jpeg(bytes);
    }
    let Some((w, h, o, l)) = best else {
        return Err(Error::new(ErrorKind::InvalidArgument, "no JPEG preview found in the RAW file"));
    };
    let jpeg = bytes[o..o + l].to_vec();
    if !has_eoi(&jpeg) {
        return Err(Error::new(ErrorKind::InvalidArgument, "the RAW file's JPEG preview is truncated"));
    }
    // Containers without TIFF IFDs carry their EXIF in the preview JPEG.
    if meta.make.is_none() && meta.model.is_none() {
        let ex = exif_meta(&jpeg);
        meta.make = ex.make;
        meta.model = ex.model;
        meta.lens = ex.lens;
        meta.software = ex.software;
        meta.date = ex.date;
        if meta.orientation == 0 {
            meta.orientation = ex.orientation;
        }
        meta.iso = meta.iso.or(ex.iso);
        meta.exposure = meta.exposure.or(ex.exposure);
        meta.f_number = meta.f_number.or(ex.f_number);
        meta.focal_length = meta.focal_length.or(ex.focal_length);
    }
    if let (Some(x), Some(y)) = (xres, yres) {
        let k = match unit {
            2 => 1.0,
            3 => 2.54,
            _ => 0.0,
        };
        if k > 0.0 && x > 1.0 && y > 1.0 {
            dpi = Some(x * k);
        }
    }
    let format = format.unwrap_or_else(|| format_from_make(&meta));
    Ok(Raw { jpeg, width: w, height: h, dpi: dpi.or(Some(300.0)), meta, format })
}
