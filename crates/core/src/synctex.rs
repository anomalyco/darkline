//! Pure-Rust SyncTeX v1 parser, warm spatial/line index, and single-shot cold query fast paths.
//! Coordinates are in `reader-core` page space: PDF points (1/72 in), origin top-left, `y` down.

use crate::error::{Error, ErrorKind, Result};
use crate::geom::{Point, Rect};
use flate2::bufread::GzDecoder;
use memchr::memmem;
use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Hard cap on decompressed `.synctex` size (512 MiB) to guard against flate bombs.
pub const MAX_DECOMPRESSED_BYTES: usize = 512 * 1024 * 1024;
const MAX_PREALLOC_BYTES: usize = 32 * 1024 * 1024;
const MIN_FORM_BUDGET_BYTES: usize = 8 * 1024 * 1024;
const TEX_SP_PER_BP: f64 = 65536.0 * 72.27 / 72.0;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InputFile { pub tag: u32, pub raw: String, pub path: PathBuf }

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncTexInfo {
    pub version: u32, pub output: String, pub magnification: i32, pub unit: i32,
    pub x_offset: i32, pub y_offset: i32, pub page_count: usize, pub inputs: Vec<InputFile>,
}

impl Default for SyncTexInfo {
    fn default() -> Self {
        Self { version: 1, output: String::new(), magnification: 1000, unit: 1, x_offset: 0, y_offset: 0, page_count: 0, inputs: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ForwardMatch { pub page: usize, pub point: Point, pub rects: Vec<Rect>, pub line: u32, pub exact: bool }

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InverseMatch { pub file: PathBuf, pub raw_file: String, pub line: u32, pub column: Option<u32>, pub tag: u32 }

fn pdf_stem(pdf_path: &Path) -> Option<(&Path, &str)> {
    let name = pdf_path.file_name()?.to_str()?;
    let stem = if name.to_ascii_lowercase().ends_with(".pdf") { &name[..name.len() - 4] } else { name };
    (!stem.is_empty()).then_some((pdf_path.parent().unwrap_or_else(|| Path::new("")), stem))
}

/// Locate `.synctex.gz` or `.synctex` (unquoted or TeX-quoted) beside `pdf_path`; skips `*(busy)`.
pub fn discover(pdf_path: &Path) -> Option<PathBuf> {
    let name = pdf_path.file_name()?.to_str()?;
    if name.ends_with("(busy)") { return None; }
    let lower = name.to_ascii_lowercase();
    if (lower.ends_with(".synctex.gz") || lower.ends_with(".synctex")) && pdf_path.is_file() {
        return Some(pdf_path.to_path_buf());
    }
    let (dir, stem) = pdf_stem(pdf_path)?;
    [format!("{stem}.synctex.gz"), format!("{stem}.synctex"), format!("\"{stem}\".synctex.gz"), format!("\"{stem}\".synctex")]
        .into_iter()
        .map(|c| if dir.as_os_str().is_empty() { PathBuf::from(c) } else { dir.join(c) })
        .find(|p| p.is_file())
}

pub fn busy_path(pdf_path: &Path) -> Option<PathBuf> {
    let (dir, stem) = pdf_stem(pdf_path)?;
    [".synctex(busy)", ".synctex.gz(busy)"].into_iter().map(|s| dir.join(format!("{stem}{s}"))).find(|p| p.exists())
}

pub fn is_busy(pdf_path: &Path) -> bool { busy_path(pdf_path).is_some() }
fn is_gzip(raw: &[u8]) -> bool { raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b }

/// Inflate `.synctex.gz` (or borrow plain `.synctex`). When `stop_sheet` is `Some(n)`, stops as
/// soon as `}<n>\n` appears, skipping decompression of trailing pages on cold inverse lookups.
fn decompress(raw: &[u8], stop_sheet: Option<u32>) -> Result<Cow<'_, [u8]>> {
    let limit_err = || Error::new(ErrorKind::Limit, format!("synctex exceeds {} MiB limit", MAX_DECOMPRESSED_BYTES >> 20));
    if !is_gzip(raw) {
        return if raw.len() > MAX_DECOMPRESSED_BYTES { Err(limit_err()) } else { Ok(Cow::Borrowed(raw)) };
    }
    let floor = raw.len().saturating_mul(4).min(MAX_PREALLOC_BYTES);
    // Bound trailer-driven preallocation to a modest multiple of the compressed input so a
    // forged 4 GiB ISIZE trailer on a tiny payload cannot trigger a multi-hundred-MiB alloc.
    let cap = raw.len().saturating_mul(16).clamp(floor, MAX_PREALLOC_BYTES);
    let hint = if raw.len() >= 18 {
        let n = raw.len();
        (u32::from_le_bytes([raw[n - 4], raw[n - 3], raw[n - 2], raw[n - 1]]) as usize).saturating_add(4096).clamp(floor, cap)
    } else { floor };
    let mut dec = GzDecoder::new(raw);
    if let Some(sheet) = stop_sheet {
        let mut marker = [0u8; 16];
        let needle = sheet_marker(&mut marker, b'}', sheet);
        let (mut out, mut buf) = (Vec::with_capacity(hint.min(1 << 20)), [0u8; 64 * 1024]);
        loop {
            let n = dec.read(&mut buf).map_err(|e| Error::new(ErrorKind::Io, format!("synctex gzip decode failed: {e}")))?;
            if n == 0 { break; }
            let from = out.len().saturating_sub(needle.len() + 2);
            out.extend_from_slice(&buf[..n]);
            if out.len() > MAX_DECOMPRESSED_BYTES { return Err(limit_err()); }
            if memmem::find_iter(&out[from..], needle).any(|p| matches!(out.get(from + p + needle.len()), Some(b'\n' | b'\r'))) { break; }
        }
        return Ok(Cow::Owned(out));
    }
    let mut out = Vec::with_capacity(hint);
    dec.take((MAX_DECOMPRESSED_BYTES as u64) + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::new(ErrorKind::Io, format!("synctex gzip decode failed: {e}")))?;
    if out.len() > MAX_DECOMPRESSED_BYTES { return Err(limit_err()); }
    Ok(Cow::Owned(out))
}

#[derive(Clone, Copy)]
struct CoordScale { scale: f64, x_off: f64, y_off: f64 }

impl CoordScale {
    fn from_info(i: &SyncTexInfo) -> Self {
        let (u, m) = (if i.unit > 0 { i.unit as f64 } else { 1.0 }, if i.magnification > 0 { i.magnification as f64 } else { 1000.0 });
        Self { scale: u * (m / 1000.0) / TEX_SP_PER_BP, x_off: i.x_offset as f64, y_off: i.y_offset as f64 }
    }
    #[inline(always)] fn x(self, h: i32) -> f32 { ((h as f64 + self.x_off) * self.scale) as f32 }
    #[inline(always)] fn y(self, v: i32) -> f32 { ((v as f64 + self.y_off) * self.scale) as f32 }
    #[inline(always)] fn rect(self, h: i32, v: i32, w: i32, ht: i32, dp: i32) -> Rect {
        let (h0, h1) = (h as f64, h as f64 + w as f64);
        let (yt, yb) = (((v as f64 - ht as f64 + self.y_off) * self.scale) as f32, ((v as f64 + dp as f64 + self.y_off) * self.scale) as f32);
        Rect::new(((h0.min(h1) + self.x_off) * self.scale) as f32, yt.min(yb), ((h0.max(h1) + self.x_off) * self.scale) as f32, yt.max(yb))
    }
}

#[derive(Clone, Copy, Debug)]
struct CompactHBox {
    x0: f32, y0: f32, x1: f32, y1: f32, max_y1: f32,
    span_start: u32, span_len: u32, depth: u16, tag: u32, line: u32, col: i32, flags: u8,
}

impl CompactHBox {
    const HAS_CONTENT: u8 = 1;
    const MIXED: u8 = 2;
    #[inline(always)] fn has_content(self) -> bool { (self.flags & Self::HAS_CONTENT) != 0 }
    #[inline(always)] fn area(self) -> f32 { (self.x1 - self.x0).max(0.0) * (self.y1 - self.y0).max(0.0) }
    #[inline(always)] fn has_extent(self) -> bool { self.x1 > self.x0 && self.y1 > self.y0 }
}

#[derive(Clone, Copy, Debug)]
struct LeafSpan { x0: f32, x1: f32, anchor_x: f32, anchor_y: f32, tag: u32, line: u32, col: i32, flags: u8 }

impl LeafSpan {
    const BOUNDARY: u8 = 1;
    const SCAFFOLDING: u8 = 2;
    #[inline(always)] fn is_boundary(self) -> bool { (self.flags & Self::BOUNDARY) != 0 }
    #[inline(always)] fn is_scaffolding(self) -> bool { (self.flags & Self::SCAFFOLDING) != 0 }
}

#[derive(Clone, Copy, Debug)]
struct ForwardEntry { tag: u32, line: u32, col: i32, page: u32, rect: Rect, point: Point, scaffolding: bool }

/// Cached in-memory SyncTeX index supporting sub-10 µs warm forward and inverse queries.
#[derive(Clone, Debug)]
pub struct SyncTexIndex {
    info: SyncTexInfo,
    base_dir: PathBuf,
    tag_to_input: FxHashMap<u32, usize>,
    forward_entries: Vec<ForwardEntry>,
    page_ranges: FxHashMap<u32, (usize, usize)>,
    page_hboxes: Vec<CompactHBox>,
    page_spans: Vec<LeafSpan>,
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| Error::new(ErrorKind::Io, format!("can't read {}: {e}", path.display())))
}

impl SyncTexIndex {
    pub fn open(synctex_path: &Path) -> Result<Self> {
        Self::from_bytes(&read_file(synctex_path)?, synctex_path.parent().map(Path::to_path_buf).unwrap_or_default())
    }
    pub fn from_bytes(raw: &[u8], base_dir: PathBuf) -> Result<Self> { parse_full(&decompress(raw, None)?, base_dir) }
    pub fn info(&self) -> SyncTexInfo { self.info.clone() }
    pub fn forward(&self, source: &Path, line: u32, column: Option<u32>) -> Option<ForwardMatch> {
        forward_from_sorted(&self.forward_entries, &resolve_source_tags(&self.info.inputs, &self.base_dir, source), line, column)
    }
    pub fn inverse(&self, page: usize, x: f32, y: f32) -> Option<InverseMatch> {
        let page_u32 = u32::try_from(page).ok()?;
        let &(s, e) = self.page_ranges.get(&page_u32)?;
        let hboxes = self.page_hboxes.get(s..e)?;
        let (tag, line, col) = inverse_on_page(hboxes, &self.page_spans, x, y)?;
        let inp = self.info.inputs.get(*self.tag_to_input.get(&tag)?)?;
        Some(InverseMatch { file: inp.path.clone(), raw_file: inp.raw.clone(), line, column: (col > 0).then_some(col as u32), tag })
    }
}

// ---------------------------------------------------------------------------
// Single-shot cold query fast paths (for headless CLI)
// ---------------------------------------------------------------------------

pub fn forward_file(synctex_path: &Path, source: &Path, line: u32, column: Option<u32>) -> Result<Option<ForwardMatch>> {
    forward_bytes(&read_file(synctex_path)?, synctex_path.parent().unwrap_or_else(|| Path::new("")), source, line, column)
}

pub fn forward_bytes(raw: &[u8], base_dir: &Path, source: &Path, line: u32, column: Option<u32>) -> Result<Option<ForwardMatch>> {
    let data = decompress(raw, None)?;
    let (info, content_offset) = parse_header(&data)?;
    let content_end = find_postamble(&data, content_offset);
    let (inputs, positions) = scan_all_inputs(&data[..content_end], base_dir);
    let tags = resolve_source_tags(&inputs, base_dir, source);
    if tags.is_empty() { return Ok(None); }
    let body = &data[content_offset..content_end];
    if body.first() == Some(&b'<') || memmem::find(body, b"\n<").is_some() {
        return Ok(forward_from_sorted(&parse_full(&data, base_dir.to_path_buf())?.forward_entries, &tags, line, column));
    }
    let scale = CoordScale::from_info(&info);
    let scan_from = tags.iter().filter_map(|t| positions.get(t).copied()).min().unwrap_or(content_offset).max(content_offset);
    let empty_forms = FxHashMap::default();
    let exact_entries = parse_sheets_matching(&data[..content_end], content_offset, scan_from, scale, &empty_forms, &tags, Some(line))?;
    let mut hits = Vec::new();
    collect_line(&exact_entries, &tags, line, true, &mut hits);
    if !hits.is_empty() {
        return Ok(group_forward_hits(&mut hits, line, true, column));
    }
    let entries = parse_sheets_matching(&data[..content_end], content_offset, scan_from, scale, &empty_forms, &tags, None)?;
    Ok(forward_from_sorted(&entries, &tags, line, column))
}

pub fn inverse_file(synctex_path: &Path, page: usize, x: f32, y: f32) -> Result<Option<InverseMatch>> {
    inverse_bytes(&read_file(synctex_path)?, synctex_path.parent().unwrap_or_else(|| Path::new("")), page, x, y)
}

pub fn inverse_bytes(raw: &[u8], base_dir: &Path, page: usize, x: f32, y: f32) -> Result<Option<InverseMatch>> {
    let Ok(sheet_u32) = u32::try_from(page.saturating_add(1)) else { return Ok(None) };
    let data = decompress(raw, Some(sheet_u32))?;
    let (info, content_offset) = parse_header(&data)?;
    let content_end = find_postamble(&data, content_offset);
    let Some((s0, s1)) = find_sheet_slice(&data[..content_end], content_offset, sheet_u32) else { return Ok(None) };
    let sheet = &data[s0..s1];
    let has_form_ref = sheet.first() == Some(&b'f') || memmem::find(sheet, b"\nf").is_some();
    let full_buf;
    let (body, sheet_ref) = if has_form_ref && is_gzip(raw) {
        full_buf = decompress(raw, None)?;
        let full_end = find_postamble(&full_buf, content_offset);
        let Some((f0, f1)) = find_sheet_slice(&full_buf[..full_end], content_offset, sheet_u32) else { return Ok(None) };
        (&full_buf[content_offset..full_end], &full_buf[f0..f1])
    } else { (&data[content_offset..content_end], sheet) };
    let forms = if has_form_ref { scan_forms(body) } else { FxHashMap::default() };
    let (mut form_costs, mut budget) = (FxHashMap::default(), form_budget(body.len()));
    let (mut hboxes, mut spans, mut scratch) = (Vec::with_capacity(256), Vec::with_capacity(512), PageScratch::default());
    parse_sheet_into(sheet_ref, page as u32, CoordScale::from_info(&info), &forms, &mut form_costs, &mut budget, &mut scratch, &mut hboxes, &mut spans, None)?;
    let Some((tag, line, col)) = inverse_on_page(&hboxes, &spans, x, y) else { return Ok(None) };
    let Some(inp) = find_single_input(&data[..content_end], tag, base_dir) else { return Ok(None) };
    Ok(Some(InverseMatch { file: inp.path, raw_file: inp.raw, line, column: (col > 0).then_some(col as u32), tag }))
}

pub fn info_file(synctex_path: &Path) -> Result<SyncTexInfo> {
    info_bytes(&read_file(synctex_path)?, synctex_path.parent().unwrap_or_else(|| Path::new("")))
}

pub fn info_bytes(raw: &[u8], base_dir: &Path) -> Result<SyncTexInfo> {
    let data = decompress(raw, None)?;
    let (mut info, content_offset) = parse_header(&data)?;
    let content_end = find_postamble(&data, content_offset);
    info.inputs = scan_all_inputs(&data[..content_end], base_dir).0;
    let body = &data[content_offset..content_end];
    let (mut sheets, mut cur) = (FxHashSet::default(), 0usize);
    while let Some(line) = next_line(body, &mut cur) {
        match line.first().copied() {
            Some(b'{') => {
                let mut p = 1;
                if let Some(n) = parse_u32(line, &mut p).filter(|&n| n >= 1) && p == line.len() {
                    sheets.insert(n);
                    let _ = advance_to_sheet_end(body, &mut cur, n);
                }
            }
            Some(b'<') => {
                let mut p = 1;
                if parse_u32(line, &mut p).is_some() && p == line.len() {
                    let _ = advance_to_form_end(body, &mut cur);
                }
            }
            _ => {}
        }
    }
    info.page_count = sheets.len();
    Ok(info)
}

// ---------------------------------------------------------------------------
// Inline byte parsing & header/input/form scanners
// ---------------------------------------------------------------------------

#[inline(always)]
fn next_line<'a>(data: &'a [u8], cursor: &mut usize) -> Option<&'a [u8]> {
    if *cursor >= data.len() { return None; }
    let rest = &data[*cursor..];
    let (line, adv) = match memchr::memchr(b'\n', rest) { Some(nl) => (&rest[..nl], nl + 1), None => (rest, rest.len()) };
    *cursor += adv;
    Some(line.strip_suffix(b"\r").unwrap_or(line))
}

#[inline(always)]
fn parse_u32(b: &[u8], pos: &mut usize) -> Option<u32> {
    let mut i = *pos;
    let d0 = b.get(i)?.wrapping_sub(b'0');
    if d0 > 9 { return None; }
    let mut val = d0 as u32;
    i += 1;
    while let Some(&c) = b.get(i) {
        let d = c.wrapping_sub(b'0');
        if d > 9 { break; }
        val = val.saturating_mul(10).saturating_add(d as u32);
        i += 1;
    }
    *pos = i;
    Some(val)
}

#[inline(always)]
fn parse_i32(b: &[u8], pos: &mut usize) -> Option<i32> {
    let mut i = *pos;
    let neg = match b.get(i)? { b'-' => { i += 1; true } b'+' => { i += 1; false } _ => false };
    let mag = parse_u32(b, &mut i)? as i64;
    *pos = i;
    Some((if neg { -mag } else { mag }).clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

#[inline(always)]
fn expect(b: &[u8], pos: &mut usize, ch: u8) -> Option<()> { (b.get(*pos) == Some(&ch)).then(|| *pos += 1) }

#[inline(always)]
fn parse_tag_line_col(b: &[u8], pos: &mut usize) -> Option<(u32, u32, i32)> {
    let tag = parse_u32(b, pos)?;
    expect(b, pos, b',')?;
    let line = parse_u32(b, pos)?;
    let col = if expect(b, pos, b',').is_some() { parse_i32(b, pos).unwrap_or(-1) } else { -1 };
    expect(b, pos, b':')?;
    Some((tag, line, col))
}

#[inline(always)]
fn parse_hv(b: &[u8], pos: &mut usize, lh: &mut i32, lv: &mut i32) -> Option<(i32, i32)> {
    let coord = |p: &mut usize, prev| if expect(b, p, b'=').is_some() { Some(prev) } else { parse_i32(b, p) };
    let h = coord(pos, *lh)?;
    expect(b, pos, b',')?;
    let v = coord(pos, *lv)?;
    (*lh, *lv) = (h, v);
    Some((h, v))
}

#[inline(always)]
fn parse_whd(b: &[u8], pos: &mut usize) -> Option<(i32, i32, i32)> {
    expect(b, pos, b':')?;
    let w = parse_i32(b, pos)?;
    expect(b, pos, b',')?;
    let ht = parse_i32(b, pos)?;
    expect(b, pos, b',')?;
    Some((w, ht, parse_i32(b, pos)?))
}

fn parse_header(data: &[u8]) -> Result<(SyncTexInfo, usize)> {
    let (mut info, mut cur, mut saw_ver) = (SyncTexInfo::default(), 0usize, false);
    while let Some(line) = next_line(data, &mut cur) {
        if let Some(r) = line.strip_prefix(b"SyncTeX Version:") { info.version = parse_u32(r, &mut 0).unwrap_or(1); saw_ver = true; }
        else if let Some(r) = line.strip_prefix(b"Output:") { info.output = String::from_utf8_lossy(r).into_owned(); }
        else if let Some(r) = line.strip_prefix(b"Magnification:") { info.magnification = parse_i32(r, &mut 0).unwrap_or(info.magnification); }
        else if let Some(r) = line.strip_prefix(b"Unit:") { info.unit = parse_i32(r, &mut 0).unwrap_or(info.unit); }
        else if let Some(r) = line.strip_prefix(b"X Offset:") { info.x_offset = parse_i32(r, &mut 0).unwrap_or(info.x_offset); }
        else if let Some(r) = line.strip_prefix(b"Y Offset:") { info.y_offset = parse_i32(r, &mut 0).unwrap_or(info.y_offset); }
        else if line == b"Content:" || line == b"Postamble:" { return Ok((info, cur)); }
    }
    if !saw_ver { return Err(Error::new(ErrorKind::InvalidPdf, "not a valid SyncTeX file (missing SyncTeX Version header)")); }
    Ok((info, data.len()))
}

fn parse_input_line(line: &[u8], base_dir: &Path) -> Option<InputFile> {
    let rest = line.strip_prefix(b"Input:")?;
    let mut p = 0;
    let tag = parse_u32(rest, &mut p)?;
    expect(rest, &mut p, b':')?;
    let raw = String::from_utf8_lossy(&rest[p..]).into_owned();
    let path = normalize_synctex_path(&raw, base_dir);
    Some(InputFile { tag, raw, path })
}

fn scan_all_inputs(data: &[u8], base_dir: &Path) -> (Vec<InputFile>, FxHashMap<u32, usize>) {
    let (mut inputs, mut positions) = (Vec::new(), FxHashMap::default());
    let mut push = |start: usize| {
        let mut c = start;
        if let Some(line) = next_line(data, &mut c) && let Some(inp) = parse_input_line(line, base_dir) {
            positions.entry(inp.tag).or_insert(start);
            inputs.push(inp);
        }
    };
    if data.starts_with(b"Input:") { push(0); }
    for pos in memmem::find_iter(data, b"\nInput:") { push(pos + 1); }
    (inputs, positions)
}

fn find_single_input(data: &[u8], tag: u32, base_dir: &Path) -> Option<InputFile> {
    let needle = format!("\nInput:{tag}:");
    let mut start = memmem::find(data, needle.as_bytes()).map(|p| p + 1).or_else(|| data.starts_with(&needle.as_bytes()[1..]).then_some(0))?;
    parse_input_line(next_line(data, &mut start)?, base_dir)
}

fn find_postamble(data: &[u8], content_offset: usize) -> usize {
    let body = &data[content_offset..];
    if body.starts_with(b"Postamble:") && matches!(body.get(10), None | Some(b'\n' | b'\r')) {
        return content_offset;
    }
    for pos in memmem::find_iter(body, b"\nPostamble:") {
        if matches!(body.get(pos + 11), None | Some(b'\n' | b'\r')) {
            return content_offset + pos + 1;
        }
    }
    data.len()
}

fn scan_forms(body: &[u8]) -> FxHashMap<u32, &[u8]> {
    let (mut forms, mut cur) = (FxHashMap::default(), 0usize);
    while let Some(line) = next_line(body, &mut cur) {
        if line == b"Postamble:" { break; }
        if line.first() == Some(&b'<') {
            let mut p = 1;
            if let Some(ftag) = parse_u32(line, &mut p) && p == line.len() {
                let (f0, f1) = (cur, advance_to_form_end(body, &mut cur));
                forms.insert(ftag, &body[f0..f1]);
            }
        }
    }
    forms
}

fn advance_to_form_end(data: &[u8], cursor: &mut usize) -> usize {
    let rest = &data[*cursor..];
    let end = if rest.first() == Some(&b'>') { *cursor }
        else if let Some(pos) = memmem::find(rest, b"\n>") { *cursor + pos }
        else { *cursor = data.len(); return data.len(); };
    *cursor = memchr::memchr(b'\n', &data[(end + 1).min(data.len())..]).map_or(data.len(), |nl| end + 1 + nl + 1);
    end
}

fn form_budget(data_len: usize) -> usize {
    data_len.saturating_mul(8).clamp(MIN_FORM_BUDGET_BYTES, MAX_DECOMPRESSED_BYTES)
}

/// Compute the total expanded byte work of form `root` using iterative post-order DFS over the
/// form graph: detects direct/mutual cycles and exponential/quadratic DAG amplification in
/// O(form bytes) before expanding any records.
fn form_expanded_bytes(root: u32, forms: &FxHashMap<u32, &[u8]>, memo: &mut FxHashMap<u32, usize>, limit: usize) -> Result<usize> {
    if let Some(&cost) = memo.get(&root) {
        return if cost > limit { Err(Error::new(ErrorKind::Limit, "SyncTeX form expansion exceeds limit")) } else { Ok(cost) };
    }
    let Some(&root_bytes) = forms.get(&root) else { return Ok(0) };
    let mut stack: Vec<(u32, usize, usize)> = vec![(root, 0, root_bytes.len().max(1))];
    let mut visiting: FxHashSet<u32> = FxHashSet::default();
    visiting.insert(root);
    while let Some(top) = stack.last_mut() {
        let fbytes = forms[&top.0];
        let mut pushed = None;
        while let Some(line) = next_line(fbytes, &mut top.1) {
            if line.first() != Some(&b'f') { continue; }
            let mut p = 1;
            let Some(child) = parse_u32(line, &mut p) else { continue };
            if expect(line, &mut p, b':').is_none() { continue; }
            let (mut lh, mut lv) = (0i32, 0i32);
            if parse_hv(line, &mut p, &mut lh, &mut lv).is_none() { continue; }
            let Some(&cbytes) = forms.get(&child) else { continue };
            if visiting.contains(&child) {
                return Err(Error::new(ErrorKind::InvalidPdf, "cyclic SyncTeX form reference"));
            }
            if let Some(&ccost) = memo.get(&child) {
                top.2 = top.2.saturating_add(ccost).saturating_add(1);
                if top.2 > limit {
                    return Err(Error::new(ErrorKind::Limit, "SyncTeX form expansion exceeds limit"));
                }
            } else {
                pushed = Some((child, cbytes.len().max(1)));
                break;
            }
        }
        if let Some((child, init_cost)) = pushed {
            if init_cost > limit {
                return Err(Error::new(ErrorKind::Limit, "SyncTeX form expansion exceeds limit"));
            }
            visiting.insert(child);
            stack.push((child, 0, init_cost));
        } else {
            let (ftag, _, cost) = stack.pop().unwrap();
            visiting.remove(&ftag);
            if cost > limit {
                return Err(Error::new(ErrorKind::Limit, "SyncTeX form expansion exceeds limit"));
            }
            memo.insert(ftag, cost);
            if let Some(parent) = stack.last_mut() {
                parent.2 = parent.2.saturating_add(cost).saturating_add(1);
                if parent.2 > limit {
                    return Err(Error::new(ErrorKind::Limit, "SyncTeX form expansion exceeds limit"));
                }
            }
        }
    }
    Ok(memo.get(&root).copied().unwrap_or(0))
}

// ---------------------------------------------------------------------------
// Unified sheet parser & index builder
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct StackFrame { hbox_idx: Option<usize>, tag: u32, line: u32, last_span: Option<usize>, same_leaves: u32, other_leaves: u32 }

#[derive(Default)]
struct PageScratch {
    stack: Vec<StackFrame>, hbox_depth: u16, temp_spans: Vec<(usize, LeafSpan)>,
    counts: Vec<usize>, offsets: Vec<usize>, raw_hboxes: Vec<CompactHBox>,
}

impl PageScratch {
    fn clear(&mut self) {
        self.stack.clear(); self.hbox_depth = 0; self.temp_spans.clear(); self.counts.clear(); self.offsets.clear(); self.raw_hboxes.clear();
    }

    fn push_hbox(&mut self, tag: u32, line: u32, col: i32, r: Rect) {
        let idx = self.raw_hboxes.len();
        self.raw_hboxes.push(CompactHBox { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y1, max_y1: r.y1, span_start: 0, span_len: 0, depth: self.hbox_depth, tag, line, col, flags: 0 });
        self.hbox_depth = self.hbox_depth.saturating_add(1);
        self.stack.push(StackFrame { hbox_idx: Some(idx), tag, line, last_span: None, same_leaves: 0, other_leaves: 0 });
    }

    #[inline(always)]
    fn pop_frame(&mut self, f: StackFrame) {
        if let Some(hidx) = f.hbox_idx {
            self.hbox_depth = self.hbox_depth.saturating_sub(1);
            if f.other_leaves > f.same_leaves { self.raw_hboxes[hidx].flags |= CompactHBox::MIXED; }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_leaf(&mut self, tag: u32, line: u32, col: i32, x0: f32, x1: f32, anchor_x: f32, anchor_y: f32, boundary: bool, own_rect: Option<Rect>) {
        let flags = u8::from(boundary) * LeafSpan::BOUNDARY;
        let Some(frame) = self.stack.iter_mut().rev().find(|f| f.hbox_idx.is_some()) else {
            if let Some(r) = own_rect.filter(|r| r.width() > 0.0 && r.height() > 0.0) {
                let idx = self.raw_hboxes.len();
                self.raw_hboxes.push(CompactHBox { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y1, max_y1: r.y1, span_start: 0, span_len: 0, depth: 0, tag, line, col, flags: CompactHBox::HAS_CONTENT });
                self.temp_spans.push((idx, LeafSpan { x0: r.x0, x1: r.x1, anchor_x, anchor_y, tag, line, col, flags }));
            }
            return;
        };
        let hidx = frame.hbox_idx.unwrap();
        if tag != frame.tag || line != frame.line { frame.other_leaves += 1; } else { frame.same_leaves += 1; }
        if let Some(last) = frame.last_span {
            let prev = &mut self.temp_spans[last].1;
            if prev.tag == tag && prev.line == line && prev.col == col && prev.is_boundary() == boundary {
                (prev.x0, prev.x1) = (prev.x0.min(x0), prev.x1.max(x1));
                return;
            }
        }
        frame.last_span = Some(self.temp_spans.len());
        self.temp_spans.push((hidx, LeafSpan { x0, x1, anchor_x, anchor_y, tag, line, col, flags }));
    }

    fn finish_sheet(&mut self, page: u32, out_hboxes: &mut Vec<CompactHBox>, out_spans: &mut Vec<LeafSpan>, out_fwd: Option<&mut Vec<ForwardEntry>>) {
        while let Some(f) = self.stack.pop() { self.pop_frame(f); }
        let n = self.raw_hboxes.len();
        if n == 0 { return; }
        self.counts.clear();
        self.counts.resize(n, 0);
        for (hidx, sp) in &mut self.temp_spans {
            let hb = &mut self.raw_hboxes[*hidx];
            if (hb.flags & CompactHBox::MIXED) != 0 && sp.is_boundary() && sp.tag == hb.tag && sp.line == hb.line { sp.flags |= LeafSpan::SCAFFOLDING; }
            else { hb.flags |= CompactHBox::HAS_CONTENT; }
            self.counts[*hidx] += 1;
        }
        let (base, mut total) = (out_spans.len(), 0usize);
        self.offsets.clear();
        for (i, &c) in self.counts.iter().enumerate() {
            self.offsets.push(total);
            let start = base.saturating_add(total);
            if let (Ok(s32), Ok(c32)) = (u32::try_from(start), u32::try_from(c)) {
                (self.raw_hboxes[i].span_start, self.raw_hboxes[i].span_len) = (s32, c32);
            }
            total = total.saturating_add(c);
        }
        out_spans.resize(base.saturating_add(total), LeafSpan { x0: 0.0, x1: 0.0, anchor_x: 0.0, anchor_y: 0.0, tag: 0, line: 0, col: -1, flags: 0 });
        for &(hidx, sp) in &self.temp_spans {
            let slot = &mut self.offsets[hidx];
            if let Some(dst) = out_spans.get_mut(base.saturating_add(*slot)) { *dst = sp; }
            *slot = slot.saturating_add(1);
        }
        if let Some(fwd) = out_fwd {
            for hb in &self.raw_hboxes {
                let rect = Rect::new(hb.x0, hb.y0, hb.x1, hb.y1);
                let s0 = hb.span_start as usize;
                let s1 = s0.saturating_add(hb.span_len as usize);
                match out_spans.get(s0..s1) {
                    Some(slice) if !slice.is_empty() => {
                        for sp in slice {
                            fwd.push(ForwardEntry { tag: sp.tag, line: sp.line, col: sp.col, page, rect, point: Point::new(sp.anchor_x, sp.anchor_y), scaffolding: sp.is_scaffolding() });
                        }
                    }
                    _ => if hb.x1 > hb.x0 || hb.y1 > hb.y0 {
                        fwd.push(ForwardEntry { tag: hb.tag, line: hb.line, col: hb.col, page, rect, point: Point::new(hb.x0, hb.y1), scaffolding: !hb.has_extent() });
                    },
                }
            }
        }
        self.raw_hboxes.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0).then_with(|| a.x0.total_cmp(&b.x0)));
        let mut max_y1 = f32::NEG_INFINITY;
        for hb in &mut self.raw_hboxes { max_y1 = max_y1.max(hb.y1); hb.max_y1 = max_y1; }
        out_hboxes.extend_from_slice(&self.raw_hboxes);
    }
}

struct RecordFrame<'a> { bytes: &'a [u8], cur: usize, dx: i32, dy: i32, lh: i32, lv: i32 }

fn parse_records(
    bytes: &[u8],
    scale: CoordScale,
    forms: &FxHashMap<u32, &[u8]>,
    form_costs: &mut FxHashMap<u32, usize>,
    form_budget: &mut usize,
    scratch: &mut PageScratch,
) -> Result<()> {
    let mut frames = vec![RecordFrame { bytes, cur: 0, dx: 0, dy: 0, lh: 0, lv: 0 }];
    while let Some(frame) = frames.last_mut() {
        let Some(line) = next_line(frame.bytes, &mut frame.cur) else {
            frames.pop();
            continue;
        };
        let Some(&b0) = line.first() else { continue };
        let mut p = 1;
        match b0 {
            b'[' => {
                if parse_tag_line_col(line, &mut p).is_some() { let _ = parse_hv(line, &mut p, &mut frame.lh, &mut frame.lv); }
                scratch.stack.push(StackFrame { hbox_idx: None, tag: 0, line: 0, last_span: None, same_leaves: 0, other_leaves: 0 });
            }
            b']' => if let Some(pos) = scratch.stack.iter().rposition(|f| f.hbox_idx.is_none()) {
                while scratch.stack.len() > pos { if let Some(f) = scratch.stack.pop() { scratch.pop_frame(f); } }
            },
            b')' => while let Some(f) = scratch.stack.pop() { scratch.pop_frame(f); if f.hbox_idx.is_some() { break; } },
            b'(' | b'x' | b'g' | b'$' | b'k' | b'h' | b'v' | b'r' => {
                let Some((tag, ln, col)) = parse_tag_line_col(line, &mut p) else { continue };
                let Some((h, v)) = parse_hv(line, &mut p, &mut frame.lh, &mut frame.lv) else { continue };
                let (rh, rv) = (h.saturating_add(frame.dx), v.saturating_add(frame.dy));
                match b0 {
                    b'(' => if let Some((w, ht, dp)) = parse_whd(line, &mut p) { scratch.push_hbox(tag, ln, col, scale.rect(rh, rv, w, ht, dp)); },
                    b'x' | b'g' | b'$' => { let (x, y) = (scale.x(rh), scale.y(rv)); scratch.push_leaf(tag, ln, col, x, x, x, y, b0 != b'$', None); }
                    b'k' => {
                        let w = if expect(line, &mut p, b':').is_some() { parse_i32(line, &mut p).unwrap_or(0) } else { 0 };
                        let (xa, xb) = (scale.x(rh.saturating_sub(w)), scale.x(rh));
                        scratch.push_leaf(tag, ln, col, xa.min(xb), xa.max(xb), xa, scale.y(rv), true, None);
                    }
                    _ => {
                        let (w, ht, dp) = parse_whd(line, &mut p).unwrap_or((0, 0, 0));
                        let r = scale.rect(rh, rv, w, ht, dp);
                        scratch.push_leaf(tag, ln, col, r.x0, r.x1, r.x0, scale.y(rv), b0 == b'h' && ht == 0 && dp == 0, Some(r));
                    }
                }
            }
            b'f' => if let Some(ftag) = parse_u32(line, &mut p) && expect(line, &mut p, b':').is_some()
                && let Some((fh, fv)) = parse_hv(line, &mut p, &mut frame.lh, &mut frame.lv) && let Some(&fbytes) = forms.get(&ftag)
            {
                let (next_dx, next_dy) = (frame.dx.saturating_add(fh), frame.dy.saturating_add(fv));
                // Validate acyclicity and total subtree cost once at the top-level sheet reference.
                if frames.len() == 1 {
                    let cost = form_expanded_bytes(ftag, forms, form_costs, *form_budget)?;
                    *form_budget = form_budget.saturating_sub(cost);
                }
                frames.push(RecordFrame { bytes: fbytes, cur: 0, dx: next_dx, dy: next_dy, lh: 0, lv: 0 });
            },
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_sheet_into(
    sheet: &[u8],
    page: u32,
    scale: CoordScale,
    forms: &FxHashMap<u32, &[u8]>,
    form_costs: &mut FxHashMap<u32, usize>,
    form_budget: &mut usize,
    scratch: &mut PageScratch,
    out_hboxes: &mut Vec<CompactHBox>,
    out_spans: &mut Vec<LeafSpan>,
    out_fwd: Option<&mut Vec<ForwardEntry>>,
) -> Result<()> {
    scratch.clear();
    parse_records(sheet, scale, forms, form_costs, form_budget, scratch)?;
    scratch.finish_sheet(page, out_hboxes, out_spans, out_fwd);
    Ok(())
}

fn parse_full(data: &[u8], base_dir: PathBuf) -> Result<SyncTexIndex> {
    let (mut info, content_offset) = parse_header(data)?;
    let content_end = find_postamble(data, content_offset);
    let scale = CoordScale::from_info(&info);
    let (mut tag_to_input, mut cur) = (FxHashMap::default(), 0usize);
    while cur < content_offset {
        if let Some(line) = next_line(data, &mut cur) && let Some(inp) = parse_input_line(line, &base_dir) {
            tag_to_input.insert(inp.tag, info.inputs.len());
            info.inputs.push(inp);
        }
    }
    let body = &data[content_offset..content_end];
    let forms = if body.first() == Some(&b'<') || memmem::find(body, b"\n<").is_some() { scan_forms(body) } else { FxHashMap::default() };
    let (mut form_costs, mut budget) = (FxHashMap::default(), form_budget(body.len()));
    let est = (body.len() / 160).max(64);
    let (mut page_hboxes, mut page_spans, mut forward_entries) = (Vec::with_capacity(est), Vec::with_capacity(est * 2), Vec::with_capacity(est * 2));
    let (mut page_ranges, mut scratch) = (FxHashMap::default(), PageScratch::default());

    cur = content_offset;
    while cur < content_end {
        let Some(line) = next_line(&data[..content_end], &mut cur) else { break };
        match line.first().copied() {
            Some(b'{') => {
                let mut p = 1;
                if let Some(sheet_num) = parse_u32(line, &mut p).filter(|&n| n >= 1) && p == line.len() {
                    let page_idx = sheet_num - 1;
                    let (s0, s1) = (cur, advance_to_sheet_end(&data[..content_end], &mut cur, sheet_num));
                    let hb0 = page_hboxes.len();
                    parse_sheet_into(&data[s0..s1], page_idx, scale, &forms, &mut form_costs, &mut budget, &mut scratch, &mut page_hboxes, &mut page_spans, Some(&mut forward_entries))?;
                    page_ranges.insert(page_idx, (hb0, page_hboxes.len()));
                }
            }
            Some(b'I') => if let Some(inp) = parse_input_line(line, &base_dir) { tag_to_input.insert(inp.tag, info.inputs.len()); info.inputs.push(inp); },
            Some(b'<') => {
                let mut p = 1;
                if parse_u32(line, &mut p).is_some() && p == line.len() {
                    let _ = advance_to_form_end(&data[..content_end], &mut cur);
                }
            }
            _ => {}
        }
    }

    info.page_count = page_ranges.len();
    sort_and_dedup_forward(&mut forward_entries);
    Ok(SyncTexIndex { info, base_dir, tag_to_input, forward_entries, page_ranges, page_hboxes, page_spans })
}

fn parse_sheets_matching(
    data: &[u8],
    content_offset: usize,
    scan_from: usize,
    scale: CoordScale,
    forms: &FxHashMap<u32, &[u8]>,
    tags: &[u32],
    exact_line: Option<u32>,
) -> Result<Vec<ForwardEntry>> {
    let mut sheets: Vec<(u32, usize, usize)> = Vec::new();
    for &tag in tags {
        let needle = match exact_line { Some(ln) => format!("{tag},{ln}"), None => format!("{tag},") };
        let (nb, finder, mut cur) = (needle.as_bytes(), memmem::Finder::new(needle.as_bytes()), scan_from);
        while cur < data.len() {
            let Some(rel) = finder.find(&data[cur..]) else { break };
            let abs = cur + rel;
            cur = abs + nb.len();
            if !(abs > content_offset && matches!(data[abs - 1], b'(' | b'x' | b'k' | b'g' | b'$' | b'h' | b'v' | b'r')
                && (abs == content_offset + 1 || data[abs - 2] == b'\n')
                && (exact_line.is_none() || matches!(data.get(abs + nb.len()), Some(b':' | b',')))) { continue; }
            let open_pos = if let Some(p) = memmem::rfind(&data[content_offset..abs], b"\n{") { content_offset + p + 1 }
                else if data[content_offset..].starts_with(b"{") { content_offset }
                else { continue };
            let mut p = 1;
            let Some(sheet_num) = parse_u32(&data[open_pos..], &mut p).filter(|&n| n >= 1) else { continue };
            if !matches!(data.get(open_pos + p), Some(b'\n' | b'\r')) { continue; }
            let s0 = memchr::memchr(b'\n', &data[open_pos..]).map_or(data.len(), |nl| open_pos + nl + 1);
            let mut end_cur = s0;
            let s1 = advance_to_sheet_end(data, &mut end_cur, sheet_num);
            if abs >= s0 && abs < s1 { sheets.push((sheet_num - 1, s0, s1)); cur = end_cur; }
        }
    }
    sheets.sort_unstable();
    sheets.dedup();
    let (mut form_costs, mut budget) = (FxHashMap::default(), form_budget(data.len()));
    let (mut hboxes, mut spans, mut entries, mut scratch) = (Vec::with_capacity(256), Vec::with_capacity(512), Vec::with_capacity(256), PageScratch::default());
    for (page, s0, s1) in sheets {
        hboxes.clear(); spans.clear();
        parse_sheet_into(&data[s0..s1], page, scale, forms, &mut form_costs, &mut budget, &mut scratch, &mut hboxes, &mut spans, Some(&mut entries))?;
    }
    sort_and_dedup_forward(&mut entries);
    Ok(entries)
}

fn sheet_marker(buf: &mut [u8; 16], brace: u8, mut num: u32) -> &[u8] {
    (buf[0], buf[1]) = (b'\n', brace);
    let (mut tmp, mut k) = ([0u8; 10], 0);
    loop { tmp[k] = b'0' + (num % 10) as u8; num /= 10; k += 1; if num == 0 { break; } }
    for i in 0..k { buf[2 + i] = tmp[k - 1 - i]; }
    &buf[..2 + k]
}

fn advance_to_sheet_end(data: &[u8], cursor: &mut usize, sheet_num: u32) -> usize {
    let start_cur = *cursor;
    let mut buf = [0u8; 16];
    let needle = sheet_marker(&mut buf, b'}', sheet_num);
    // Empty sheet: `}<sheet_num>` begins immediately at `start_cur`.
    if data[start_cur..].starts_with(&needle[1..]) {
        let after = start_cur + needle.len() - 1;
        if matches!(data.get(after), None | Some(b'\n' | b'\r')) {
            *cursor = memchr::memchr(b'\n', &data[after..]).map_or(data.len(), |nl| after + nl + 1);
            return start_cur;
        }
    }
    if let Some(pos) = memmem::find(&data[start_cur..], needle) {
        let (end, after) = (start_cur + pos, start_cur + pos + needle.len());
        if matches!(data.get(after), None | Some(b'\n' | b'\r')) && memmem::find(&data[start_cur..end], b"\n{").is_none() {
            *cursor = memchr::memchr(b'\n', &data[after..]).map_or(data.len(), |nl| after + nl + 1);
            return end;
        }
    }
    let mut scan = start_cur;
    while scan < data.len() {
        let line_start = scan;
        let Some(line) = next_line(data, &mut scan) else { break };
        let is_close = line.first() == Some(&b'}') && {
            let mut p = 1;
            parse_u32(line, &mut p) == Some(sheet_num) && p == line.len()
        };
        if is_close || line.first() == Some(&b'{') || line == b"Postamble:" {
            *cursor = if is_close { scan } else { line_start };
            return line_start;
        }
    }
    *cursor = data.len();
    data.len()
}

fn find_sheet_slice(data: &[u8], content_offset: usize, sheet_u32: u32) -> Option<(usize, usize)> {
    if sheet_u32 == 0 { return None; }
    let mut buf = [0u8; 16];
    let needle = sheet_marker(&mut buf, b'{', sheet_u32);
    let start = if data[content_offset..].starts_with(&needle[1..]) && matches!(data.get(content_offset + needle.len() - 1), Some(b'\n' | b'\r')) {
        let after = content_offset + needle.len() - 1;
        memchr::memchr(b'\n', &data[after..]).map_or(data.len(), |nl| after + nl + 1)
    } else {
        let base = content_offset.saturating_sub(1);
        memmem::find_iter(&data[base..], needle).find_map(|pos| {
            let after = base + pos + needle.len();
            matches!(data.get(after), Some(b'\n' | b'\r')).then(|| memchr::memchr(b'\n', &data[after..]).map_or(data.len(), |nl| after + nl + 1))
        })?
    };
    let mut cur = start;
    let end = advance_to_sheet_end(data, &mut cur, sheet_u32);
    (start <= end && end <= data.len()).then_some((start, end))
}

fn sort_and_dedup_forward(entries: &mut Vec<ForwardEntry>) {
    entries.sort_unstable_by(|a, b| {
        (a.tag, a.line, a.scaffolding, a.page)
            .cmp(&(b.tag, b.line, b.scaffolding, b.page))
            .then_with(|| a.rect.y0.total_cmp(&b.rect.y0))
            .then_with(|| a.rect.x0.total_cmp(&b.rect.x0))
    });
    entries.dedup_by(|a, b| {
        (a.tag, a.line, a.scaffolding, a.col, a.page) == (b.tag, b.line, b.scaffolding, b.col, b.page)
            && (a.rect.x0 - b.rect.x0).abs() < 0.01 && (a.rect.y0 - b.rect.y0).abs() < 0.01
            && (a.rect.x1 - b.rect.x1).abs() < 0.01 && (a.rect.y1 - b.rect.y1).abs() < 0.01
    });
}

// ---------------------------------------------------------------------------
// Query engines & source path resolution
// ---------------------------------------------------------------------------

fn collect_line(entries: &[ForwardEntry], tags: &[u32], line: u32, skip_scaffolding: bool, out: &mut Vec<ForwardEntry>) {
    for &tag in tags {
        for e in &entries[entries.partition_point(|e| (e.tag, e.line) < (tag, line))..] {
            if e.tag != tag || e.line != line { break; }
            if !skip_scaffolding || !e.scaffolding { out.push(*e); }
        }
    }
}

fn forward_from_sorted(entries: &[ForwardEntry], tags: &[u32], line: u32, column: Option<u32>) -> Option<ForwardMatch> {
    if entries.is_empty() || tags.is_empty() { return None; }
    let mut hits = Vec::new();
    collect_line(entries, tags, line, true, &mut hits);
    if !hits.is_empty() { return group_forward_hits(&mut hits, line, true, column); }

    let mut best: Option<(u32, u32, bool)> = None;
    for &tag in tags {
        let slice = &entries[entries.partition_point(|e| e.tag < tag)..entries.partition_point(|e| e.tag <= tag)];
        let pos = slice.partition_point(|e| e.line < line);
        if let Some(e) = slice[pos..].iter().find(|e| !e.scaffolding) {
            let d = e.line.saturating_sub(line);
            if best.is_none_or(|(bd, _, _)| d < bd) { best = Some((d, e.line, true)); }
        }
        if let Some(e) = slice[..pos].iter().rev().find(|e| !e.scaffolding) {
            let d = line.saturating_sub(e.line);
            if best.is_none_or(|(bd, _, bf)| d < bd || (d == bd && !bf)) { best = Some((d, e.line, false)); }
        }
    }
    if let Some((_, target, _)) = best {
        collect_line(entries, tags, target, true, &mut hits);
        if !hits.is_empty() { return group_forward_hits(&mut hits, target, false, column); }
    }
    collect_line(entries, tags, line, false, &mut hits);
    group_forward_hits(&mut hits, line, true, column)
}

fn group_forward_hits(hits: &mut Vec<ForwardEntry>, line: u32, exact: bool, column: Option<u32>) -> Option<ForwardMatch> {
    if hits.is_empty() { return None; }
    if let Some(want) = column.filter(|&c| c > 0).map(|c| c as i32)
        && let Some(min_d) = hits.iter().filter(|h| h.col > 0).map(|h| (h.col - want).abs()).min()
    {
        hits.retain(|h| h.col > 0 && (h.col - want).abs() == min_d);
    }
    hits.sort_unstable_by(|a, b| a.page.cmp(&b.page).then_with(|| a.rect.y0.total_cmp(&b.rect.y0)).then_with(|| a.rect.x0.total_cmp(&b.rect.x0)));
    let (page, point, mut rects) = (hits[0].page as usize, hits[0].point, Vec::<Rect>::new());
    for h in hits.iter().take_while(|h| h.page as usize == page) {
        let r = h.rect;
        if !rects.iter().any(|o| (o.x0 - r.x0).abs() < 0.25 && (o.y0 - r.y0).abs() < 0.25 && (o.x1 - r.x1).abs() < 0.25 && (o.y1 - r.y1).abs() < 0.25) {
            rects.push(r);
        }
    }
    if rects.len() > 1 {
        let orig = rects.clone();
        rects.retain(|r| !orig.iter().any(|o| o != r && o.x0 <= r.x0 + 0.5 && o.y0 <= r.y0 + 0.5 && o.x1 >= r.x1 - 0.5 && o.y1 >= r.y1 - 0.5 && o.area() > r.area() + 1.0));
        if rects.is_empty() { rects = orig; }
    }
    Some(ForwardMatch { page, point, rects, line, exact })
}

fn inverse_on_page(hboxes: &[CompactHBox], spans: &[LeafSpan], px: f32, py: f32) -> Option<(u32, u32, i32)> {
    if hboxes.is_empty() || !px.is_finite() || !py.is_finite() { return None; }
    let hi = hboxes.partition_point(|b| b.y0 <= py);
    let mut best_enc: Option<(usize, bool, f32, u16)> = None;
    for idx in (0..hi).rev() {
        let b = hboxes[idx];
        if b.max_y1 < py { break; }
        if py <= b.y1 && b.x0 <= px && px <= b.x1 && b.has_extent() {
            let (c, a) = (b.has_content(), b.area());
            if best_enc.is_none_or(|(_, bc, ba, bd)| (c && !bc) || (c == bc && (a < ba - 0.5 || ((a - ba).abs() <= 0.5 && b.depth > bd)))) {
                best_enc = Some((idx, c, a, b.depth));
            }
        }
    }
    if let Some((idx, _, _, _)) = best_enc { return Some(pick_span(hboxes[idx], spans, px)); }

    let mut best: Option<(usize, f32, f32, u16)> = None;
    for req_content in [true, false] {
        let consider = |best: &mut Option<(usize, f32, f32, u16)>, idx: usize| {
            let b = hboxes[idx];
            if (req_content && (!b.has_content() || !b.has_extent())) || (!b.has_extent() && b.span_len == 0) { return; }
            let (dx, dy) = ((b.x0 - px).max(0.0).max(px - b.x1), (b.y0 - py).max(0.0).max(py - b.y1));
            let (d2, a) = (dx * dx + dy * dy, b.area());
            if best.is_none_or(|(_, bd2, ba, bd)| d2 < bd2 - 1e-3 || ((d2 - bd2).abs() <= 1e-3 && (a < ba - 0.5 || ((a - ba).abs() <= 0.5 && b.depth > bd)))) {
                *best = Some((idx, d2, a, b.depth));
            }
        };
        for (idx, hb) in hboxes.iter().enumerate().skip(hi) {
            if best.is_some_and(|(_, bd2, _, _)| (hb.y0 - py).powi(2) > bd2) { break; }
            consider(&mut best, idx);
        }
        for idx in (0..hi).rev() {
            if best.is_some_and(|(_, bd2, _, _)| (py - hboxes[idx].max_y1).max(0.0).powi(2) > bd2) { break; }
            consider(&mut best, idx);
        }
        if let Some((idx, _, _, _)) = best { return Some(pick_span(hboxes[idx], spans, px)); }
    }
    None
}

#[inline]
fn pick_span(hb: CompactHBox, spans: &[LeafSpan], px: f32) -> (u32, u32, i32) {
    let s0 = hb.span_start as usize;
    let slice = spans.get(s0..s0.saturating_add(hb.span_len as usize)).unwrap_or(&[]);
    for req_content in [true, false] {
        if let Some(sp) = slice.iter().filter(|s| !req_content || !s.is_scaffolding())
            .min_by(|a, b| ((a.x0 - px).max(0.0).max(px - a.x1)).total_cmp(&((b.x0 - px).max(0.0).max(px - b.x1))))
        { return (sp.tag, sp.line, sp.col); }
    }
    (hb.tag, hb.line, hb.col)
}

pub fn normalize_synctex_path(raw: &str, base_dir: &Path) -> PathBuf {
    let p = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    lexical_normalize(&if p.is_absolute() || base_dir.as_os_str().is_empty() { p.to_path_buf() } else { base_dir.join(p) })
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => { out.pop(); }
            Component::ParentDir if out.is_absolute() => {}
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

fn fold_case(s: &str) -> String { if cfg!(any(target_os = "macos", windows)) { s.to_ascii_lowercase() } else { s.to_string() } }
fn path_key(p: &Path) -> String { let s = p.to_string_lossy().replace('\\', "/"); fold_case(s.strip_prefix("//?/").unwrap_or(&s)) }

fn resolve_source_tags(inputs: &[InputFile], base_dir: &Path, source: &Path) -> Vec<u32> {
    if inputs.is_empty() { return Vec::new(); }
    let mut queries = vec![source.to_path_buf()];
    if source.extension().is_none() { let mut s = source.as_os_str().to_os_string(); s.push(".tex"); queries.push(PathBuf::from(s)); }
    let cwd = std::env::current_dir().ok();
    for q in &queries {
        let mut keys = Vec::new();
        if q.is_absolute() { keys.push(path_key(&lexical_normalize(q))); } else {
            if !base_dir.as_os_str().is_empty() { keys.push(path_key(&lexical_normalize(&base_dir.join(q)))); }
            if let Some(c) = &cwd { keys.push(path_key(&lexical_normalize(&c.join(q)))); }
            keys.push(path_key(&lexical_normalize(q)));
        }
        let hits: Vec<u32> = inputs.iter().filter(|i| keys.contains(&path_key(&i.path))).map(|i| i.tag).collect();
        if !hits.is_empty() { return hits; }
    }
    for q in &queries {
        let canon = std::fs::canonicalize(q).ok().or_else(|| (!q.is_absolute() && !base_dir.as_os_str().is_empty()).then(|| std::fs::canonicalize(base_dir.join(q)).ok()).flatten());
        if let Some(qk) = canon.map(|c| path_key(&c)) {
            let hits: Vec<u32> = inputs.iter().filter(|i| std::fs::canonicalize(&i.path).ok().is_some_and(|ic| path_key(&ic) == qk)).map(|i| i.tag).collect();
            if !hits.is_empty() { return hits; }
        }
    }
    let parts = |p: &Path| -> Vec<String> {
        lexical_normalize(p).components().filter_map(|c| match c { Component::Normal(o) => Some(fold_case(&o.to_string_lossy())), _ => None }).collect()
    };
    for q in &queries {
        let qp = parts(q);
        if qp.is_empty() { continue; }
        let (mut best_len, mut best) = (0usize, Vec::<(u32, bool)>::new());
        for inp in inputs {
            let m = qp.iter().rev().zip(parts(&inp.path).iter().rev()).take_while(|(a, b)| a == b).count();
            if m == 0 { continue; }
            if m > best_len { best_len = m; best.clear(); }
            if m == best_len { best.push((inp.tag, inp.raw.contains("texmf"))); }
        }
        if !best.is_empty() {
            let proj: Vec<u32> = best.iter().filter(|(_, tx)| !tx).map(|(t, _)| *t).collect();
            return if !proj.is_empty() { proj } else { best.into_iter().map(|(t, _)| t).collect() };
        }
    }
    Vec::new()
}
