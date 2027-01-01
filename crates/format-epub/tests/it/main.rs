#![forbid(unsafe_code)]

use std::io::{Cursor, Write};
use std::sync::{Arc, OnceLock};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use reader_format_epub::{
    CancelFn, Color, DecodedImage, DrawCmd, EpubBook, EpubLayout, Error, FlowLocation, FontFace, FontProvider,
    GenericFamily, LayoutAlign, LayoutFont, LayoutOptions, Limits, LinkTarget, Metadata, NotePreview,
    PageLayout, PageProgression, PaginationMode, PaginationState, ResolvedTocEntry, SharedBytes, TocEntry,
};
use sha1::{Digest, Sha1};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

// ---------------------------------------------------------------------------
// In-memory archive and document builders
// ---------------------------------------------------------------------------

const CONTAINER_XML: &str = "<?xml version=\"1.0\"?>\n<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>";

fn zip_with_methods(entries: Vec<(String, Vec<u8>, bool)>) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out);
        for (name, data, deflate) in entries {
            let method = if deflate {
                CompressionMethod::Deflated
            } else {
                CompressionMethod::Stored
            };
            let options = SimpleFileOptions::default()
                .compression_method(method)
                .unix_permissions(0o644);
            writer.start_file(name, options).expect("start zip entry");
            writer.write_all(&data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    out.into_inner()
}

fn zip_entries(entries: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mapped = entries
        .into_iter()
        .map(|(name, data)| {
            let deflate = name != "mimetype";
            (name, data, deflate)
        })
        .collect();
    zip_with_methods(mapped)
}

fn build_epub(mut files: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mut entries = vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec(), false),
        ("META-INF/container.xml".to_string(), CONTAINER_XML.as_bytes().to_vec(), true),
    ];
    entries.extend(files.drain(..).map(|(name, data)| (name, data, true)));
    zip_with_methods(entries)
}

fn text_file(path: &str, text: &str) -> (String, Vec<u8>) {
    (path.to_string(), text.as_bytes().to_vec())
}

fn opf_doc(
    version: &str,
    metadata: &str,
    manifest_items: &str,
    spine_attrs: &str,
    spine_items: &str,
) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"{version}\" unique-identifier=\"pub-id\">\
<metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">{metadata}</metadata>\
<manifest>{manifest_items}</manifest>\
<spine{spine_attrs}>{spine_items}</spine>\
</package>"
    )
}

fn xhtml_doc(title: &str, head_extra: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\">\
<head><title>{title}</title>{head_extra}</head>\
<body>{body}</body></html>"
    )
}

// ---------------------------------------------------------------------------
// Deterministic in-memory TrueType font (no OS fonts, no disk reads)
// ---------------------------------------------------------------------------

fn font_chars() -> Vec<char> {
    let mut chars: Vec<char> = (0x20u32..=0x7E).filter_map(char::from_u32).collect();
    for cp in [0x00A0u32, 0x00E9, 0x2013, 0x2014, 0x2018, 0x2019, 0x201C, 0x201D] {
        if let Some(ch) = char::from_u32(cp) {
            chars.push(ch);
        }
    }
    for cp in 0x05D0u32..=0x05EA {
        if let Some(ch) = char::from_u32(cp) {
            chars.push(ch);
        }
    }
    for cp in 0x0621u32..=0x064A {
        if let Some(ch) = char::from_u32(cp) {
            chars.push(ch);
        }
    }
    chars.sort_unstable();
    chars.dedup();
    chars
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_i16(out: &mut Vec<u8>, value: i16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn power_of_two_floor(n: usize) -> usize {
    let mut p = 1usize;
    while p.saturating_mul(2) <= n {
        p *= 2;
    }
    p
}

fn log2_power(p: usize) -> u16 {
    let mut value = p;
    let mut count = 0u16;
    while value > 1 {
        value >>= 1;
        count += 1;
    }
    count
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for chunk in chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 4];
        buf[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(buf));
    }
    sum
}

fn round4(n: usize) -> usize {
    (n + 3) & !3
}

fn synthetic_glyph() -> Vec<u8> {
    let mut glyph = Vec::with_capacity(34);
    push_i16(&mut glyph, 1);
    push_i16(&mut glyph, 50);
    push_i16(&mut glyph, 0);
    push_i16(&mut glyph, 550);
    push_i16(&mut glyph, 700);
    push_u16(&mut glyph, 3);
    push_u16(&mut glyph, 0);
    glyph.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    for dx in [50i16, 0, 500, 0] {
        push_i16(&mut glyph, dx);
    }
    for dy in [0i16, 700, 0, -700] {
        push_i16(&mut glyph, dy);
    }
    glyph
}

fn cmap_subtable(chars: &[char]) -> Vec<u8> {
    let mut entries: Vec<(u16, u16)> = chars
        .iter()
        .enumerate()
        .filter_map(|(i, &ch)| u16::try_from(ch as u32).ok().map(|code| (code, (i + 1) as u16)))
        .collect();
    entries.sort_by_key(|&(code, _)| code);
    entries.push((0xFFFF, 0));
    let seg_count = entries.len();
    let length = 16 + seg_count * 8;
    let pow = power_of_two_floor(seg_count);
    let search_range = (pow * 2) as u16;
    let entry_selector = log2_power(pow);
    let range_shift = ((seg_count - pow) * 2) as u16;

    let mut sub = Vec::with_capacity(length);
    push_u16(&mut sub, 4);
    push_u16(&mut sub, length as u16);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, (seg_count * 2) as u16);
    push_u16(&mut sub, search_range);
    push_u16(&mut sub, entry_selector);
    push_u16(&mut sub, range_shift);
    for &(code, _) in &entries {
        push_u16(&mut sub, code);
    }
    push_u16(&mut sub, 0);
    for &(code, _) in &entries {
        push_u16(&mut sub, code);
    }
    for &(code, gid) in &entries {
        push_u16(&mut sub, gid.wrapping_sub(code));
    }
    for _ in 0..seg_count {
        push_u16(&mut sub, 0);
    }
    sub
}

fn synthetic_font_tables() -> Vec<([u8; 4], Vec<u8>)> {
    let chars = font_chars();
    let glyph_count = chars.len() + 1;
    let glyph = synthetic_glyph();
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

    let mut head = Vec::with_capacity(54);
    push_u32(&mut head, 0x0001_0000);
    push_u32(&mut head, 0x0001_0000);
    push_u32(&mut head, 0);
    push_u32(&mut head, 0x5F0F_3CF5);
    push_u16(&mut head, 0);
    push_u16(&mut head, 1000);
    head.extend_from_slice(&0i64.to_be_bytes());
    head.extend_from_slice(&0i64.to_be_bytes());
    push_i16(&mut head, 50);
    push_i16(&mut head, 0);
    push_i16(&mut head, 550);
    push_i16(&mut head, 700);
    push_u16(&mut head, 0);
    push_u16(&mut head, 8);
    push_i16(&mut head, 2);
    push_i16(&mut head, 0);
    push_i16(&mut head, 0);
    tables.push((*b"head", head));

    let mut hhea = Vec::with_capacity(36);
    push_u32(&mut hhea, 0x0001_0000);
    push_i16(&mut hhea, 880);
    push_i16(&mut hhea, -120);
    push_i16(&mut hhea, 0);
    push_u16(&mut hhea, 600);
    push_i16(&mut hhea, 50);
    push_i16(&mut hhea, 50);
    push_i16(&mut hhea, 550);
    push_i16(&mut hhea, 1);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    for _ in 0..4 {
        push_i16(&mut hhea, 0);
    }
    push_i16(&mut hhea, 0);
    push_u16(&mut hhea, glyph_count as u16);
    tables.push((*b"hhea", hhea));

    let mut maxp = Vec::with_capacity(32);
    push_u32(&mut maxp, 0x0001_0000);
    for value in [
        glyph_count as u16,
        4,
        1,
        0,
        0,
        2,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ] {
        push_u16(&mut maxp, value);
    }
    tables.push((*b"maxp", maxp));

    let mut hmtx = Vec::with_capacity(glyph_count * 4);
    for _ in 0..glyph_count {
        push_u16(&mut hmtx, 600);
        push_i16(&mut hmtx, 50);
    }
    tables.push((*b"hmtx", hmtx));

    let mut loca = Vec::with_capacity((glyph_count + 1) * 2);
    let mut glyf = Vec::new();
    let glyph_len = glyph.len() as u16;
    let mut offset = 0u16;
    for gid in 0..glyph_count {
        push_u16(&mut loca, offset / 2);
        if gid != 0 {
            offset = offset.wrapping_add(glyph_len);
        }
    }
    push_u16(&mut loca, offset / 2);
    for _ in 1..glyph_count {
        glyf.extend_from_slice(&glyph);
    }
    tables.push((*b"loca", loca));
    tables.push((*b"glyf", glyf));

    let sub = cmap_subtable(&chars);
    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0);
    push_u16(&mut cmap, 1);
    push_u16(&mut cmap, 3);
    push_u16(&mut cmap, 1);
    push_u32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);
    tables.push((*b"cmap", cmap));

    let mut post = Vec::with_capacity(32);
    push_u32(&mut post, 0x0003_0000);
    push_u32(&mut post, 0);
    push_i16(&mut post, -100);
    push_i16(&mut post, 50);
    push_u32(&mut post, 0);
    for _ in 0..4 {
        push_u32(&mut post, 0);
    }
    tables.push((*b"post", post));

    let mut os2 = Vec::with_capacity(78);
    push_u16(&mut os2, 0);
    push_i16(&mut os2, 600);
    push_u16(&mut os2, 400);
    push_u16(&mut os2, 5);
    push_u16(&mut os2, 0);
    for value in [650i16, 600, 0, 75, 650, 600, 0, 350, 50, 300, 0] {
        push_i16(&mut os2, value);
    }
    os2.extend_from_slice(&[2, 0, 5, 0, 0, 0, 0, 0, 0, 0]);
    for _ in 0..4 {
        push_u32(&mut os2, 0);
    }
    os2.extend_from_slice(b"TEST");
    push_u16(&mut os2, 0x0040);
    push_u16(&mut os2, 0x0020);
    push_u16(&mut os2, 0x064A);
    push_i16(&mut os2, 880);
    push_i16(&mut os2, -120);
    push_i16(&mut os2, 0);
    push_u16(&mut os2, 880);
    push_u16(&mut os2, 120);
    tables.push((*b"OS/2", os2));

    let names: [(u16, &str); 4] = [
        (1, "Layout Test"),
        (2, "Regular"),
        (4, "Layout Test Regular"),
        (6, "LayoutTest-Regular"),
    ];
    let mut strings = Vec::new();
    let mut records = Vec::new();
    for (name_id, value) in names {
        let utf16: Vec<u16> = value.encode_utf16().collect();
        let start = strings.len() as u16;
        for unit in &utf16 {
            push_u16(&mut strings, *unit);
        }
        records.push((name_id, utf16.len() as u16 * 2, start));
    }
    let mut name = Vec::new();
    push_u16(&mut name, 0);
    push_u16(&mut name, names.len() as u16);
    push_u16(&mut name, (6 + 12 * names.len()) as u16);
    for (name_id, length, start) in records {
        push_u16(&mut name, 3);
        push_u16(&mut name, 1);
        push_u16(&mut name, 0x0409);
        push_u16(&mut name, name_id);
        push_u16(&mut name, length);
        push_u16(&mut name, start);
    }
    name.extend_from_slice(&strings);
    tables.push((*b"name", name));

    tables.sort_by_key(|t| t.0);
    tables
}

fn build_sfnt_file(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let n = tables.len();
    let pow = power_of_two_floor(n);
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, n as u16);
    push_u16(&mut out, (pow * 16) as u16);
    push_u16(&mut out, log2_power(pow));
    push_u16(&mut out, ((n - pow) * 16) as u16);

    let mut offset = 12 + 16 * n;
    for (tag, data) in tables {
        out.extend_from_slice(tag);
        push_u32(&mut out, table_checksum(data));
        push_u32(&mut out, offset as u32);
        push_u32(&mut out, data.len() as u32);
        offset += round4(data.len());
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn synthetic_font() -> &'static [u8] {
    static FONT: OnceLock<Vec<u8>> = OnceLock::new();
    FONT.get_or_init(|| build_sfnt_file(&synthetic_font_tables()))
}

fn sfnt_tables(ttf: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let count = usize::from(u16::from_be_bytes([ttf[4], ttf[5]]));
    let mut tables = Vec::with_capacity(count);
    for index in 0..count {
        let off = 12 + 16 * index;
        let tag = [ttf[off], ttf[off + 1], ttf[off + 2], ttf[off + 3]];
        let table_off = u32::from_be_bytes([ttf[off + 8], ttf[off + 9], ttf[off + 10], ttf[off + 11]]) as usize;
        let len = u32::from_be_bytes([ttf[off + 12], ttf[off + 13], ttf[off + 14], ttf[off + 15]]) as usize;
        tables.push((tag, ttf[table_off..table_off + len].to_vec()));
    }
    tables
}

fn woff1_from_ttf(ttf: &[u8]) -> Vec<u8> {
    let mut tables = sfnt_tables(ttf);
    tables.sort_by_key(|t| t.0);
    let n = tables.len();
    let total_sfnt_size = 12 + 16 * n
        + tables.iter().map(|(_, data)| round4(data.len())).sum::<usize>();

    let mut packed: Vec<([u8; 4], Vec<u8>, usize, u32)> = Vec::with_capacity(n);
    for (tag, data) in tables {
        let mut orig = data;
        if tag == *b"head" && orig.len() >= 12 {
            orig[8..12].fill(0);
        }
        let checksum = table_checksum(&orig);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&orig).expect("zlib write");
        let compressed = encoder.finish().expect("zlib finish");
        let stored = if compressed.len() < orig.len() {
            compressed
        } else {
            orig.clone()
        };
        packed.push((tag, stored, orig.len(), checksum));
    }

    let directory_size = 44 + 20 * n;
    let mut offsets = Vec::with_capacity(n);
    let mut cursor = directory_size;
    for (_, stored, _, _) in &packed {
        offsets.push(cursor);
        cursor += round4(stored.len());
    }
    let total_len = cursor;

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"wOFF");
    push_u32(&mut out, 0x0001_0000);
    push_u32(&mut out, total_len as u32);
    push_u16(&mut out, n as u16);
    push_u16(&mut out, 0);
    push_u32(&mut out, total_sfnt_size as u32);
    push_u16(&mut out, 1);
    push_u16(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    for (index, (tag, stored, orig_len, checksum)) in packed.iter().enumerate() {
        out.extend_from_slice(tag);
        push_u32(&mut out, offsets[index] as u32);
        push_u32(&mut out, stored.len() as u32);
        push_u32(&mut out, *orig_len as u32);
        push_u32(&mut out, *checksum);
    }
    for (_, stored, _, _) in &packed {
        out.extend_from_slice(stored);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// In-memory raster builders
// ---------------------------------------------------------------------------

fn png_rgba_2x2(pixels: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(pixels).expect("png pixels");
        writer.finish().expect("png finish");
    }
    out
}

fn gif_2x2(palette: &[u8], pixels: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, 2, 2, palette).expect("gif encoder");
        let frame = gif::Frame::from_indexed_pixels(2, 2, pixels.to_vec(), None);
        encoder.write_frame(&frame).expect("gif frame");
    }
    out
}

fn jpeg_16x16() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode("/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDABALDA4MChAODQ4SERATGCgaGBYWGDEjJR0oOjM9PDkzODdASFxOQERXRTc4UG1RV19iZ2hnPk1xeXBkeFxlZ2P/2wBDARESEhgVGC8aGi9jQjhCY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2P/wAARCAAQABADASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAX/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAABQb/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCUAOU7/9k=")
        .expect("valid embedded JPEG")
}

// ---------------------------------------------------------------------------
// Font providers
// ---------------------------------------------------------------------------

struct TestFonts {
    face: FontFace,
}

impl TestFonts {
    fn new() -> Self {
        let shared: SharedBytes = Arc::new(synthetic_font().to_vec());
        Self { face: (shared, 0) }
    }
}

impl FontProvider for TestFonts {
    fn family(&self, _name: &str, _bold: bool, _italic: bool) -> Option<FontFace> {
        Some(self.face.clone())
    }

    fn generic(&self, _family: GenericFamily, _bold: bool, _italic: bool) -> Option<FontFace> {
        Some(self.face.clone())
    }

    fn covering(&self, _ch: char, _script: [u8; 4], _lang: Option<&str>) -> Option<FontFace> {
        Some(self.face.clone())
    }
}

struct EmptyFonts;

impl FontProvider for EmptyFonts {
    fn family(&self, _name: &str, _bold: bool, _italic: bool) -> Option<FontFace> {
        None
    }

    fn generic(&self, _family: GenericFamily, _bold: bool, _italic: bool) -> Option<FontFace> {
        None
    }

    fn covering(&self, _ch: char, _script: [u8; 4], _lang: Option<&str>) -> Option<FontFace> {
        None
    }
}



// ---------------------------------------------------------------------------
// Thin adapters around the public book/layout API
// ---------------------------------------------------------------------------

fn open_epub(bytes: Vec<u8>, fonts: Arc<dyn FontProvider>) -> Result<Arc<EpubBook>, Error> {
    open_epub_limits(bytes, Limits::DESKTOP, fonts)
}

fn open_epub_limits(
    bytes: Vec<u8>,
    limits: Limits,
    fonts: Arc<dyn FontProvider>,
) -> Result<Arc<EpubBook>, Error> {
    open_epub_cancel(bytes, limits, fonts, None)
}

fn open_epub_cancel(
    bytes: Vec<u8>,
    limits: Limits,
    fonts: Arc<dyn FontProvider>,
    cancel: Option<CancelFn<'_>>,
) -> Result<Arc<EpubBook>, Error> {
    let shared: SharedBytes = Arc::new(bytes);
    EpubBook::open(shared, limits, fonts, cancel)
}

fn book_meta(book: &EpubBook) -> &Metadata {
    book.metadata()
}

fn book_toc(book: &EpubBook) -> Vec<TocEntry> {
    book.toc().to_vec()
}

fn book_is_fixed_layout(book: &EpubBook) -> bool {
    book.is_fixed_layout()
}

fn book_is_reflowable(book: &EpubBook) -> bool {
    book.is_reflowable()
}

fn layout_epub(
    book: &Arc<EpubBook>,
    opts: &LayoutOptions,
    _fonts: Arc<dyn FontProvider>,
) -> Result<EpubLayout, Error> {
    book.layout(opts, None)
}

fn layout_pages(layout: &EpubLayout) -> Vec<PageLayout> {
    let count = layout.page_count();
    let mut pages = Vec::with_capacity(count);
    for index in 0..count {
        pages.push(layout.page(index, None).expect("page layout"));
    }
    pages
}

fn layout_page(layout: &EpubLayout, index: usize) -> Option<PageLayout> {
    layout.page(index, None).ok()
}

fn page_count(layout: &EpubLayout) -> usize {
    layout.page_count()
}

fn layout_pagination_state(layout: &EpubLayout) -> PaginationState {
    layout.pagination_state()
}

fn settle_epub(layout: &EpubLayout) -> Result<Option<EpubLayout>, Error> {
    layout.settle_pagination(None)
}

fn reflow_epub(
    layout: &EpubLayout,
    opts: &LayoutOptions,
    _fonts: Arc<dyn FontProvider>,
) -> Result<EpubLayout, Error> {
    layout.reflow(opts, None)
}

fn anchor_at(layout: &EpubLayout, page: usize, top: Option<f32>) -> FlowLocation {
    layout.anchor_at(page, top)
}

fn locate(layout: &EpubLayout, loc: &FlowLocation) -> Option<(usize, Option<f32>)> {
    layout.locate(loc)
}

fn layout_resolved_toc(layout: &EpubLayout) -> Vec<ResolvedTocEntry> {
    layout.outline()
}

fn note_preview(layout: &EpubLayout, page: usize, link_index: usize) -> Option<NotePreview> {
    layout.note_preview(page, link_index, None)
}

fn decode_image(layout: &EpubLayout, key: &str) -> Option<DecodedImage> {
    layout.book().decode_image(key, None, None).map(|image| (*image).clone())
}

fn outline_element_count(layout: &EpubLayout, font_id: u32, gid: u32) -> usize {
    layout
        .book()
        .glyph_outline(font_id, gid)
        .map(|path| path.elements().len())
        .unwrap_or(0)
}

fn layout_is_fixed_layout(layout: &EpubLayout) -> bool {
    layout.book().is_fixed_layout()
}

fn layout_is_reflowable(layout: &EpubLayout) -> bool {
    layout.book().is_reflowable()
}

fn layout_progression(layout: &EpubLayout) -> PageProgression {
    layout.book().metadata().progression
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn probe_magic_and_wild_epub() {
    use reader_format_epub::probe;

    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut state = 0x1234_5678u32;
    let pad: String = (0..8192)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            char::from(ALPHABET[(state & 63) as usize])
        })
        .collect();
    let ocf = build_epub(vec![text_file("OEBPS/pad.xhtml", &pad)]);
    assert!(ocf.len() > 1024);
    assert_eq!(probe(&ocf, None), 250);
    assert_eq!(probe(&ocf[..1024], None), 250);

    let no_mimetype = zip_entries(vec![
        ("META-INF/container.xml".to_string(), CONTAINER_XML.as_bytes().to_vec()),
        ("OEBPS/content.opf".to_string(), b"<package/>".to_vec()),
    ]);
    assert_eq!(probe(&no_mimetype, Some("epub")), 200);
    assert_eq!(probe(&no_mimetype, Some(".EPUB")), 200);

    let compressed_mimetype = zip_with_methods(vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec(), true),
        ("META-INF/container.xml".to_string(), CONTAINER_XML.as_bytes().to_vec(), true),
    ]);
    assert_eq!(probe(&compressed_mimetype, Some("epub")), 200);

    assert_eq!(probe(b"not a zip archive at all", None), 0);
    assert_eq!(probe(&[], None), 0);
    let plain_zip = zip_entries(vec![("readme.txt".to_string(), b"plain contents".to_vec())]);
    assert_eq!(probe(&plain_zip, None), 0);
    assert_eq!(probe(&plain_zip, Some("txt")), 0);
}


#[test]
fn open_epub3_nav_and_epub2_ncx_nested_toc() {
    let nav = xhtml_doc(
        "Nav",
        "",
        r#"<nav epub:type="toc" id="toc"><h1>Contents</h1><ol>
<li><a href="text/ch%201.xhtml#sec%20one">Chapter One</a>
<ol><li><a href="text/ch%201.xhtml#sub%20two">Section A</a></li></ol>
</li>
<li><span>Part Heading</span>
<ol><li><a href="text/ch2.xhtml">Chapter Two</a></li></ol>
</li>
</ol></nav>"#,
    );
    let ch1 = xhtml_doc(
        "Chapter One",
        "",
        r#"<h1 id="sec one">Chapter One</h1><h2 id="sub two">Section A</h2><p>Words in chapter one.</p>"#,
    );
    let ch2 = xhtml_doc("Chapter Two", "", "<h1>Chapter Two</h1><p>Words in chapter two.</p>");
    let meta = r#"<dc:title>Nav Book</dc:title>
<dc:creator>First Author</dc:creator><dc:creator>Second Author</dc:creator>
<dc:subject>Fiction</dc:subject><dc:subject>Testing</dc:subject>
<dc:description>A description.</dc:description>
<dc:publisher>Test Press</dc:publisher>
<dc:date>2026-12-29</dc:date>
<dc:language>en</dc:language><dc:language>de</dc:language>
<dc:identifier id="alt">isbn-alt</dc:identifier>
<dc:identifier id="pub-id">urn:isbn:9780000000001</dc:identifier>
<meta property="dcterms:modified">2026-12-29T00:00:00Z</meta>"#;
    let manifest = r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
<item id="ch1" href="text/ch%201.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#);
    let epub3 = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/nav.xhtml", &nav),
        text_file("OEBPS/text/ch 1.xhtml", &ch1),
        text_file("OEBPS/text/ch2.xhtml", &ch2),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub3, fonts.clone()).expect("open EPUB 3");
    let meta = book_meta(&book);
    assert_eq!(meta.version, "3.0");
    assert_eq!(meta.title.as_deref(), Some("Nav Book"));
    assert_eq!(meta.creators, vec!["First Author".to_string(), "Second Author".to_string()]);
    assert_eq!(meta.subjects, vec!["Fiction".to_string(), "Testing".to_string()]);
    assert_eq!(meta.description.as_deref(), Some("A description."));
    assert_eq!(meta.publisher.as_deref(), Some("Test Press"));
    assert_eq!(meta.date.as_deref(), Some("2026-12-29"));
    assert_eq!(meta.modified.as_deref(), Some("2026-12-29T00:00:00Z"));
    assert_eq!(meta.languages, vec!["en".to_string(), "de".to_string()]);
    assert_eq!(meta.unique_identifier.as_deref(), Some("urn:isbn:9780000000001"));
    assert!(meta.identifiers.iter().any(|id| id == "isbn-alt"));
    assert!(meta.identifiers.iter().any(|id| id == "urn:isbn:9780000000001"));

    let toc = book_toc(&book);
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0].title, "Chapter One");
    assert_eq!(toc[0].spine, Some(0));
    assert_eq!(toc[0].anchor.as_deref(), Some("sec one"));
    assert_eq!(toc[0].children.len(), 1);
    assert_eq!(toc[0].children[0].title, "Section A");
    assert_eq!(toc[0].children[0].spine, Some(0));
    assert_eq!(toc[0].children[0].anchor.as_deref(), Some("sub two"));
    assert_eq!(toc[1].title, "Part Heading");
    assert_eq!(toc[1].spine, None);
    assert_eq!(toc[1].anchor, None);
    assert_eq!(toc[1].children.len(), 1);
    assert_eq!(toc[1].children[0].title, "Chapter Two");
    assert_eq!(toc[1].children[0].spine, Some(1));
    assert_eq!(toc[1].children[0].anchor, None);

    let opts = base_layout_opts();
    let layout = layout_epub(&book, &opts, fonts.clone()).expect("layout EPUB 3");
    let resolved = layout_resolved_toc(&layout);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].title, "Chapter One");
    assert!(resolved[0].page.is_some());
    assert!(resolved[0].top.is_some());
    assert_eq!(resolved[0].children[0].title, "Section A");
    assert!(resolved[0].children[0].page.is_some());
    assert_eq!(resolved[1].title, "Part Heading");
    assert_eq!(resolved[1].page, None);
    assert_eq!(resolved[1].top, None);
    assert_eq!(resolved[1].children[0].title, "Chapter Two");
    assert!(resolved[1].children[0].page.is_some());

    // EPUB 2 NCX with scrambled playOrder values.
    let ncx = r#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
<head><meta name="dtb:uid" content="x"/></head>
<docTitle><text>NCX Book</text></docTitle>
<navMap>
<navPoint id="np3" playOrder="3"><navLabel><text>Third In Document</text></navLabel><content src="text/ch2.xhtml"/></navPoint>
<navPoint id="np1" playOrder="1"><navLabel><text>First In Document</text></navLabel><content src="text/ch%201.xhtml#frag%20x"/>
<navPoint id="np2" playOrder="2"><navLabel><text>Nested Child</text></navLabel><content src="text/ch%201.xhtml#frag%20y"/></navPoint>
</navPoint>
</navMap></ncx>"#;
    let ch1_ncx = xhtml_doc(
        "First",
        "",
        r#"<h1 id="frag x">First In Document</h1><h2 id="frag y">Nested Child</h2><p>NCX body.</p>"#,
    );
    let ch2_ncx = xhtml_doc("Second", "", "<h1>Third In Document</h1><p>NCX second.</p>");
    let meta2 = r#"<dc:title>NCX Book</dc:title><dc:creator>Ncx Author</dc:creator>
<dc:language>en</dc:language><dc:identifier id="pub-id">urn:uuid:11111111-2222-3333-4444-555555555555</dc:identifier>"#;
    let manifest2 = r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
<item id="ch1" href="text/ch%201.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf2 = opf_doc("2.0", meta2, manifest2, r#" toc="ncx""#, r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#);
    let epub2 = build_epub(vec![
        text_file("OEBPS/content.opf", &opf2),
        text_file("OEBPS/toc.ncx", ncx),
        text_file("OEBPS/text/ch 1.xhtml", &ch1_ncx),
        text_file("OEBPS/text/ch2.xhtml", &ch2_ncx),
    ]);
    let book2 = open_epub(epub2, fonts.clone()).expect("open EPUB 2");
    let meta2 = book_meta(&book2);
    assert_eq!(meta2.version, "2.0");
    assert_eq!(meta2.title.as_deref(), Some("NCX Book"));
    assert_eq!(meta2.unique_identifier.as_deref(), Some("urn:uuid:11111111-2222-3333-4444-555555555555"));
    let toc2 = book_toc(&book2);
    assert_eq!(toc2.len(), 2);
    assert_eq!(toc2[0].title, "Third In Document");
    assert_eq!(toc2[0].spine, Some(1));
    assert_eq!(toc2[0].anchor, None);
    assert_eq!(toc2[1].title, "First In Document");
    assert_eq!(toc2[1].spine, Some(0));
    assert_eq!(toc2[1].anchor.as_deref(), Some("frag x"));
    assert_eq!(toc2[1].children.len(), 1);
    assert_eq!(toc2[1].children[0].title, "Nested Child");
    assert_eq!(toc2[1].children[0].spine, Some(0));
    assert_eq!(toc2[1].children[0].anchor.as_deref(), Some("frag y"));
    let layout2 = layout_epub(&book2, &opts, fonts).expect("layout EPUB 2");
    let resolved2 = layout_resolved_toc(&layout2);
    assert_eq!(resolved2[0].title, "Third In Document");
    assert_eq!(resolved2[1].title, "First In Document");
    assert_eq!(resolved2[1].children[0].title, "Nested Child");
    assert!(resolved2[1].children[0].page.is_some());
}

#[test]
fn malformed_xhtml_recovery() {
    let broken = r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE html [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Recovery</title>
<script>EvilScriptToken();</script></head><body>
<p>BeforeDoctypeWord Alpha&nbsp;Beta&mdash;Gamma&rsquo;s</p>
<p>Tom & Jerry</p>
<p class="one" class="two">DuplicateAttrWord</p>
<p>Line<br>BreakWord<img src="missing.png" alt="PicAltWord"><hr>AfterRuleWord</p>
<ul><li>ListItemWord<li>SecondItemWord<p>UnclosedParaWord</p><div/>SelfClosingDivWord
<p>&xxe; EntityWord</p>
</body></html>"#;
    let utf16_text = xhtml_doc("Utf16", "", "<p>Utf16Word café</p>");
    let mut utf16_bytes = vec![0xFF, 0xFE];
    for unit in utf16_text.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut cp1252 = Vec::new();
    cp1252.extend_from_slice(
        b"<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Old</title></head><body><p>WindowsWord caf",
    );
    cp1252.push(0xE9);
    cp1252.push(b' ');
    cp1252.push(0x93);
    cp1252.extend_from_slice(b"quoted");
    cp1252.push(0x94);
    cp1252.push(b' ');
    cp1252.push(0x97);
    cp1252.extend_from_slice(b" dashword</p></body></html>");

    let meta = r#"<dc:title>Recovery Book</dc:title><dc:identifier id="pub-id">urn:isbn:9780000000002</dc:identifier><dc:language>en</dc:language>"#;
    let manifest = r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
<item id="ch3" href="ch3.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/><itemref idref="ch2"/><itemref idref="ch3"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        ("OEBPS/ch1.xhtml".to_string(), broken.as_bytes().to_vec()),
        ("OEBPS/ch2.xhtml".to_string(), utf16_bytes),
        ("OEBPS/ch3.xhtml".to_string(), cp1252),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open malformed EPUB");
    let opts = base_layout_opts();
    let layout = layout_epub(&book, &opts, fonts).expect("layout malformed EPUB");
    let pages = layout_pages(&layout);
    assert!(!pages.is_empty());
    let text = pages_text(&pages);
    for word in [
        "BeforeDoctypeWord",
        "Alpha",
        "Beta",
        "Gamma",
        "Tom",
        "Jerry",
        "DuplicateAttrWord",
        "Line",
        "BreakWord",
        "AfterRuleWord",
        "ListItemWord",
        "SecondItemWord",
        "UnclosedParaWord",
        "SelfClosingDivWord",
        "EntityWord",
        "Utf16Word",
        "café",
        "WindowsWord",
        "quoted",
        "dashword",
    ] {
        assert!(text.contains(word), "missing real word {word:?} in {text:?}");
    }
    assert!(!text.contains("EvilScriptToken"));
    assert!(!text.contains("root:x:0:0"));
    assert!(!text.contains("&nbsp;"));
    assert!(!text.contains("&mdash;"));
    assert!(!text.contains("&rsquo;"));
    assert!(text.contains("Gamma"));
    assert!(text.contains("café"));
}


fn font_epub(
    font_path: &str,
    font_media: &str,
    css_src: &str,
    font_bytes: Vec<u8>,
    identifier: &str,
    encryption_xml: Option<&str>,
    chapter_text: &str,
) -> Vec<u8> {
    let css = format!(
        "@font-face {{ font-family: \"Embedded Face\"; src: url(\"{css_src}\"); }}\nbody {{ font-family: \"Embedded Face\"; }}"
    );
    let chapter = xhtml_doc(
        "Font Chapter",
        r#"<link rel="stylesheet" type="text/css" href="../styles/book.css"/>"#,
        &format!("<p>{chapter_text}</p>"),
    );
    let meta = format!(
        "<dc:title>Font Book</dc:title><dc:language>en</dc:language><dc:identifier id=\"pub-id\">{identifier}</dc:identifier>"
    );
    let manifest = format!(
        r#"<item id="font" href="{font_path}" media-type="{font_media}"/>
<item id="css" href="styles/book.css" media-type="text/css"/>
<item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>"#
    );
    let opf = opf_doc("3.0", &meta, &manifest, "", r#"<itemref idref="ch1"/>"#);
    let mut files = vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/book.css", &css),
        text_file("OEBPS/text/ch1.xhtml", &chapter),
        (format!("OEBPS/{font_path}"), font_bytes),
    ];
    if let Some(xml) = encryption_xml {
        files.push(text_file("META-INF/encryption.xml", xml));
    }
    build_epub(files)
}

fn obfuscation_xml(algorithm: &str, uri: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
<enc:EncryptedData>
<enc:EncryptionMethod Algorithm="{algorithm}"/>
<enc:CipherData><enc:CipherReference URI="{uri}"/></enc:CipherData>
</enc:EncryptedData>
</encryption>"#
    )
}

#[test]
fn drm_vs_font_obfuscation() {
    let ttf = synthetic_font().to_vec();
    let fonts_empty: Arc<dyn FontProvider> = Arc::new(EmptyFonts);
    let opts = base_layout_opts();

    // IDPF font obfuscation: SHA-1 of whitespace-stripped unique identifier, first 1040 bytes.
    let idpf_id = "urn:isbn: 978 1234567890";
    let idpf_font = idpf_obfuscate(&ttf, idpf_id);
    assert_ne!(&idpf_font[..64], &ttf[..64]);
    let enc = obfuscation_xml("http://www.idpf.org/2008/embedding", "OEBPS/fonts/test.ttf");
    let epub = font_epub(
        "fonts/test.ttf",
        "application/x-font-ttf",
        "../fonts/test.ttf",
        idpf_font,
        idpf_id,
        Some(&enc),
        "ObfuscatedFontWord",
    );
    let book = open_epub(epub, fonts_empty.clone()).expect("IDPF-obfuscated font EPUB opens");
    let layout = layout_epub(&book, &opts, fonts_empty.clone()).expect("layout IDPF font");
    assert_shaped_with_outline(&layout, "ObfuscatedFontWord");

    // Legacy UUID font obfuscation: 16-byte UUID key, first 1024 bytes.
    let uuid_id = "urn:uuid:12345678-9abc-def0-1234-56789abcdef0";
    let uuid_font = legacy_uuid_obfuscate(&ttf, uuid_id);
    assert_ne!(&uuid_font[..64], &ttf[..64]);
    let enc = obfuscation_xml("http://ns.adobe.com/pdf/enc#RC", "OEBPS/fonts/test.ttf");
    let epub = font_epub(
        "fonts/test.ttf",
        "application/x-font-ttf",
        "../fonts/test.ttf",
        uuid_font,
        uuid_id,
        Some(&enc),
        "LegacyFontWord",
    );
    let book = open_epub(epub, fonts_empty.clone()).expect("UUID-obfuscated font EPUB opens");
    let layout = layout_epub(&book, &opts, fonts_empty.clone()).expect("layout UUID font");
    assert_shaped_with_outline(&layout, "LegacyFontWord");

    // Weak rights envelope with plaintext spine is not content DRM.
    let weak_chapter = xhtml_doc("Weak", "", "<p>WeakRightsWord</p>");
    let weak_opf = opf_doc(
        "3.0",
        r#"<dc:title>Weak</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:weak</dc:identifier>"#,
        r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let weak = build_epub(vec![
        text_file("OEBPS/content.opf", &weak_opf),
        text_file("OEBPS/ch1.xhtml", &weak_chapter),
        text_file(
            "META-INF/rights.xml",
            r#"<?xml version="1.0" encoding="utf-8"?><rights><kdrm><timestamp>2026-12-29T00:00:00Z</timestamp></kdrm></rights>"#,
        ),
    ]);
    let fonts_test: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(weak, fonts_test.clone()).expect("weak rights EPUB opens");
    let layout = layout_epub(&book, &opts, fonts_test).expect("layout weak rights EPUB");
    assert!(pages_text(&layout_pages(&layout)).contains("WeakRightsWord"));

    // Real encrypted spine resources are rejected as DrmProtected.
    let ciphertext: Vec<u8> = (0..96u8).map(|i| i.wrapping_mul(37) ^ 0xA5).collect();
    let encrypted_spine = |extra: Vec<(String, Vec<u8>)>| -> Vec<u8> {
        let opf = opf_doc(
            "3.0",
            r#"<dc:title>Locked</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:locked</dc:identifier>"#,
            r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
            "",
            r#"<itemref idref="ch1"/>"#,
        );
        let mut files = vec![
            text_file("OEBPS/content.opf", &opf),
            ("OEBPS/ch1.xhtml".to_string(), ciphertext.clone()),
        ];
        files.extend(extra);
        build_epub(files)
    };

    let enc_aes128 = obfuscation_xml("http://www.w3.org/2001/04/xmlenc#aes128-cbc", "OEBPS/ch1.xhtml");
    let rights = r#"<?xml version="1.0" encoding="utf-8"?><rights xmlns="http://ns.adobe.com/adept"><encryptedKey>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==</encryptedKey></rights>"#;
    let aes128 = encrypted_spine(vec![
        text_file("META-INF/encryption.xml", &enc_aes128),
        text_file("META-INF/rights.xml", rights),
    ]);
    let res = open_epub(aes128, fonts_empty.clone());
    assert!(matches!(res, Err(Error::DrmProtected(_))), "AES-128 spine must be DRM-protected");

    let enc_lcp = obfuscation_xml("http://www.w3.org/2001/04/xmlenc#aes256-cbc", "OEBPS/ch1.xhtml");
    let lcpl = r#"{"id":"book","encryption":{"profile":"http://readium.org/lcp/basic-profile","content_key_algorithm":"http://www.w3.org/2001/04/xmlenc#aes256-cbc"}}"#;
    let lcp = encrypted_spine(vec![
        text_file("META-INF/encryption.xml", &enc_lcp),
        text_file("META-INF/license.lcpl", lcpl),
    ]);
    let res = open_epub(lcp, fonts_empty.clone());
    assert!(matches!(res, Err(Error::DrmProtected(_))), "LCP spine must be DRM-protected");

    let enc_sinf = obfuscation_xml("http://itunes.apple.com/ns/epub", "OEBPS/ch1.xhtml");
    let sinf = encrypted_spine(vec![
        text_file("META-INF/encryption.xml", &enc_sinf),
        text_file("META-INF/sinf.xml", r#"<sinf><sData>AAAA</sData></sinf>"#),
    ]);
    let res = open_epub(sinf, fonts_empty);
    assert!(matches!(res, Err(Error::DrmProtected(_))), "sinf spine must be DRM-protected");
}

#[test]
fn woff1_embedded_font_unpack() {
    let woff = woff1_from_ttf(synthetic_font());
    assert_eq!(&woff[..4], b"wOFF");
    let enc = None;
    let epub = font_epub(
        "fonts/test.woff",
        "application/font-woff",
        "../fonts/test.woff",
        woff,
        "urn:isbn:woff",
        enc,
        "WoffShapedWord",
    );
    let fonts: Arc<dyn FontProvider> = Arc::new(EmptyFonts);
    let book = open_epub(epub, fonts.clone()).expect("open WOFF font EPUB");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout WOFF font");
    assert_shaped_with_outline(&layout, "WoffShapedWord");
}

#[test]
fn security_limits_zip_traversal_and_bomb() {
    let fonts: Arc<dyn FontProvider> = Arc::new(EmptyFonts);
    let valid_chapter = xhtml_doc("Security", "", "<p>Safe chapter.</p>");
    let build = |href: &str, chapter_bytes: Vec<u8>, extras: Vec<(String, Vec<u8>)>| -> Vec<u8> {
        let manifest = format!(r#"<item id="ch1" href="{href}" media-type="application/xhtml+xml"/>"#);
        let opf = opf_doc(
            "3.0",
            r#"<dc:title>Security</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:sec</dc:identifier>"#,
            &manifest,
            "",
            r#"<itemref idref="ch1"/>"#,
        );
        let mut files = vec![
            text_file("OEBPS/content.opf", &opf),
            ("OEBPS/ch1.xhtml".to_string(), chapter_bytes),
        ];
        files.extend(extras);
        build_epub(files)
    };

    // ZIP entry traversal is rejected by container opening.
    let zip_traversal = build(
        "ch1.xhtml",
        valid_chapter.as_bytes().to_vec(),
        vec![("../escape.xhtml".to_string(), b"<p>escape</p>".to_vec())],
    );
    let res = open_epub_limits(zip_traversal, Limits::DESKTOP, fonts.clone());
    assert!(matches!(res, Err(Error::Invalid(_))), "ZIP path traversal must be rejected");

    // Manifest href traversal above the container root is rejected by package parsing.
    let root_container = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let root_opf = opf_doc(
        "3.0",
        r#"<dc:title>Security</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:sec</dc:identifier>"#,
        r#"<item id="ch1" href="../escape.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let href_traversal = zip_with_methods(vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec(), false),
        ("META-INF/container.xml".to_string(), root_container.as_bytes().to_vec(), true),
        ("content.opf".to_string(), root_opf.into_bytes(), true),
        ("ch1.xhtml".to_string(), valid_chapter.as_bytes().to_vec(), true),
    ]);
    let res = open_epub_limits(href_traversal, Limits::DESKTOP, fonts.clone());
    assert!(matches!(res, Err(Error::Invalid(_))), "manifest href traversal must be rejected");

    // Too many ZIP entries exceeds Limits::TEST.
    let mut many_extras = Vec::new();
    for index in 0..270 {
        many_extras.push((format!("OEBPS/extra/f{index}.txt"), b"x".to_vec()));
    }
    let many = build("ch1.xhtml", valid_chapter.as_bytes().to_vec(), many_extras);
    let res = open_epub_limits(many, Limits::TEST, fonts.clone());
    assert!(matches!(res, Err(Error::Limit(_))), "too many ZIP entries must hit Limits::TEST");

    // Oversized plus high-ratio deflated entry under Limits::TEST.
    let oversized = format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>{}</p></body></html>",
        "a ".repeat(2 * 1024 * 1024)
    );
    let high_ratio = format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>{}</p></body></html>",
        "a".repeat(100_000)
    );
    for (label, chapter) in [("oversized", oversized), ("high-ratio", high_ratio)] {
        let bomb = build("ch1.xhtml", chapter.into_bytes(), Vec::new());
        let result = match open_epub_limits(bomb, Limits::TEST, fonts.clone()) {
            Ok(book) => layout_epub(&book, &base_layout_opts(), fonts.clone()).map(|_| ()),
            Err(err) => Err(err),
        };
        assert!(matches!(result, Err(Error::Limit(_))), "{label} ZIP bomb must hit Limits::TEST");
    }

    // A cancel callback returning true aborts immediately.
    let cancel_true = || true;
    let cancel: CancelFn<'_> = &cancel_true;
    let ok_epub = build("ch1.xhtml", valid_chapter.into_bytes(), Vec::new());
    let res = open_epub_cancel(ok_epub, Limits::DESKTOP, fonts, Some(cancel));
    assert!(matches!(res, Err(Error::Cancelled)));
}


fn base_layout_opts() -> LayoutOptions {
    LayoutOptions {
        page_width_pt: 420.0,
        page_height_pt: 595.0,
        font: LayoutFont::Publisher,
        font_size_pt: 12.0,
        line_height: 1.45,
        margin_horizontal_pt: 48.0,
        margin_vertical_pt: 42.0,
        align: LayoutAlign::Publisher,
        hyphenate: false,
        publisher_styles: true,
        pagination: PaginationMode::Paginated,
        eager: true,
    }
}

fn assert_glyph_bounds(pages: &[PageLayout], expected_w: f32, expected_h: f32) {
    assert!(!pages.is_empty(), "layout produced no pages");
    for page in pages {
        assert!(page.width.is_finite() && page.height.is_finite());
        assert!((page.width - expected_w).abs() < 0.01, "page width {} != {expected_w}", page.width);
        assert!((page.height - expected_h).abs() < 0.01, "page height {} != {expected_h}", page.height);
        for glyph in &page.glyphs {
            let rect = glyph.rect;
            assert!(rect.is_finite(), "non-finite glyph rect {rect:?}");
            assert!(rect.x0 >= -0.5 && rect.x1 <= page.width + 0.5, "glyph x out of page: {rect:?} / {}", page.width);
            assert!(rect.y0 >= -0.5 && rect.y1 <= page.height + 0.5, "glyph y out of page: {rect:?} / {}", page.height);
        }
    }
}

fn assert_words_present(pages: &[PageLayout], words: &[String]) {
    let text = pages_text(pages);
    for word in words {
        assert!(text.contains(word.as_str()), "dropped source word {word:?}");
    }
}

fn reflow_fixture() -> (Vec<u8>, Vec<String>) {
    let mut files = Vec::new();
    let mut words = Vec::new();
    let mut manifest = String::new();
    let mut spine = String::new();
    for ch in 0..3 {
        let mut body = String::from("<h1>ChapterHeading</h1>");
        for para in 0..6 {
            body.push_str("<p>");
            for word in 0..20 {
                let token = format!("chap{ch}para{para}word{word}");
                if !(para == 0 && word == 0) {
                    body.push(' ');
                }
                body.push_str(&token);
                words.push(token);
            }
            body.push_str(".</p>");
        }
        let name = format!("ch{ch}.xhtml");
        files.push(text_file(&format!("OEBPS/{name}"), &xhtml_doc("Chapter", "", &body)));
        manifest.push_str(&format!(r#"<item id="ch{ch}" href="{name}" media-type="application/xhtml+xml"/>"#));
        spine.push_str(&format!(r#"<itemref idref="ch{ch}"/>"#));
    }
    let meta = r#"<dc:title>Reflow</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:reflow</dc:identifier>"#;
    let opf = opf_doc("3.0", meta, &manifest, "", &spine);
    files.push(text_file("OEBPS/content.opf", &opf));
    (build_epub(files), words)
}

#[test]
fn reflow_preserves_all_words_and_anchor() {
    let (epub, words) = reflow_fixture();
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open reflow book");

    for font in [LayoutFont::Publisher, LayoutFont::Serif, LayoutFont::Sans, LayoutFont::Mono] {
        let mut counts = Vec::new();
        for size in [9.0f32, 12.0, 18.0, 24.0] {
            let mut opts = base_layout_opts();
            opts.font = font.clone();
            opts.font_size_pt = size;
            let layout = layout_epub(&book, &opts, fonts.clone()).expect("layout reflow sweep");
            let pages = layout_pages(&layout);
            assert_glyph_bounds(&pages, 420.0, 595.0);
            assert_words_present(&pages, &words);
            counts.push(page_count(&layout));
        }
        assert!(counts.windows(2).all(|pair| pair[1] >= pair[0]), "page count not monotonic for {font:?}: {counts:?}");
        assert!(counts[3] > counts[0], "24 pt must need more pages than 9 pt for {font:?}: {counts:?}");
    }

    let variants = [
        (LayoutAlign::Publisher, true, 20.0, 20.0),
        (LayoutAlign::Publisher, false, 80.0, 60.0),
        (LayoutAlign::Start, true, 80.0, 60.0),
        (LayoutAlign::Start, false, 20.0, 20.0),
        (LayoutAlign::Justify, true, 20.0, 20.0),
        (LayoutAlign::Justify, false, 80.0, 60.0),
    ];
    for (align, styles, margin_h, margin_v) in variants {
        for size in [12.0f32, 18.0] {
            let mut opts = base_layout_opts();
            opts.align = align;
            opts.publisher_styles = styles;
            opts.margin_horizontal_pt = margin_h;
            opts.margin_vertical_pt = margin_v;
            opts.font_size_pt = size;
            let layout = layout_epub(&book, &opts, fonts.clone()).expect("layout reflow variant");
            let pages = layout_pages(&layout);
            assert_glyph_bounds(&pages, 420.0, 595.0);
            assert_words_present(&pages, &words);
            assert!(page_count(&layout) > 0);
        }
    }

    let primary = layout_epub(&book, &base_layout_opts(), fonts.clone()).expect("layout primary reflow");
    let pages = layout_pages(&primary);
    let page_idx = pages
        .iter()
        .enumerate()
        .find_map(|(index, page)| (page.blocks.len() > 1).then_some((index, page)))
        .expect("at least one page with blocks")
        .0;
    let page = &pages[page_idx];
    let span = page.blocks[page.blocks.len() / 2];
    let y = span.y_top + (span.y_bottom - span.y_top).max(0.0) * 0.25;
    let loc = anchor_at(&primary, page_idx, Some(y));
    assert!(loc.spine < 3, "anchor chapter out of range: {loc:?}");
    assert_eq!(loc.block, span.block, "anchor_at must report the block under the point");

    let mut opts2 = base_layout_opts();
    opts2.font = LayoutFont::Sans;
    opts2.font_size_pt = 16.0;
    opts2.align = LayoutAlign::Justify;
    opts2.margin_horizontal_pt = 30.0;
    let reflowed = reflow_epub(&primary, &opts2, fonts.clone()).expect("reflow");
    let reflowed_pages = layout_pages(&reflowed);
    assert_glyph_bounds(&reflowed_pages, 420.0, 595.0);
    assert_words_present(&reflowed_pages, &words);
    let (new_page, new_top) = locate(&reflowed, &loc).expect("locate after reflow");
    assert!(new_page < page_count(&reflowed));
    let loc2 = anchor_at(&reflowed, new_page, new_top);
    assert_eq!(loc2.spine, loc.spine, "reflow moved the anchor to another chapter");
    assert_eq!(loc2.block, loc.block, "reflow moved the anchor to another block");
}

#[test]
fn table_never_clips_right_edge() {
    let long_token = "VeryLongUnbreakableTokenABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let body = format!(
        r#"<table>
<caption>WideTableCaptionToken</caption>
<colgroup><col style="width:16%"/><col style="width:16%"/><col style="width:16%"/><col style="width:16%"/><col style="width:16%"/><col style="width:16%"/></colgroup>
<thead><tr><th colspan="2">GroupOneHeading</th><th rowspan="2">TallHeaderCell</th><th>HeaderFourCell</th><th>HeaderFiveCell</th><th>HeaderSixCell</th></tr></thead>
<tbody>
<tr><td>Row1One</td><td>Row1Two</td><td>Row1Three</td><td>Row1Four</td><td>Row1Five</td></tr>
<tr><td>Row2One</td><td>Row2Two</td><td colspan="2">SpanColThree</td><td rowspan="2">SpanRowTwo</td><td>Row2Six</td></tr>
<tr><td colspan="3">{long_token}</td><td>Row3Four</td><td>Row3Six</td></tr>
</tbody></table>"#
    );
    let css = "table { width: 100%; border-collapse: collapse; } td, th { border: 1px solid #000; padding: 1pt; }";
    let chapter = xhtml_doc(
        "Table",
        r#"<link rel="stylesheet" type="text/css" href="../styles/book.css"/>"#,
        &body,
    );
    let meta = r#"<dc:title>Table</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:table</dc:identifier>"#;
    let manifest = r#"<item id="css" href="styles/book.css" media-type="text/css"/>
<item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/book.css", css),
        text_file("OEBPS/text/ch1.xhtml", &chapter),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open table book");
    let mut opts = base_layout_opts();
    opts.page_width_pt = 300.0;
    opts.page_height_pt = 500.0;
    opts.margin_horizontal_pt = 20.0;
    opts.margin_vertical_pt = 20.0;
    let layout = layout_epub(&book, &opts, fonts).expect("layout table");
    let pages = layout_pages(&layout);
    assert_glyph_bounds(&pages, 300.0, 500.0);
    let text = pages_text(&pages);
    for word in [
        "WideTableCaptionToken",
        "GroupOneHeading",
        "TallHeaderCell",
        "HeaderFourCell",
        "HeaderFiveCell",
        "HeaderSixCell",
        "Row1One",
        "Row1Two",
        "Row1Three",
        "Row1Four",
        "Row1Five",
        "Row2One",
        "Row2Two",
        "SpanColThree",
        "SpanRowTwo",
        "Row2Six",
        long_token,
        "Row3Four",
        "Row3Six",
    ] {
        assert!(text.contains(word), "table dropped word {word:?}");
    }
    for page in &pages {
        for glyph in &page.glyphs {
            assert!(glyph.rect.x0 >= -0.5 && glyph.rect.x1 <= page.width + 0.5, "table glyph clipped: {:?}", glyph.rect);
        }
    }
}

#[test]
fn heading_keep_with_next_and_no_blank_leading_page() {
    let css = "p, h1, h2 { margin: 0; padding: 0; font-size: 12pt; line-height: 1.45; }";
    let ch1 = xhtml_doc(
        "One",
        r#"<link rel="stylesheet" type="text/css" href="../styles/book.css"/>"#,
        r#"<h1 style="page-break-before: always">ChapterOneHeading</h1><p>ChapterOneBodyWord</p>"#,
    );
    let mut body = String::new();
    for index in 0..28 {
        body.push_str(&format!("<p>FillerLine{index}</p>"));
    }
    body.push_str(r#"<h2>KeepHeadingToken</h2><p>FollowingParagraphToken fills the remaining space with enough words to wrap onto more lines.</p>"#);
    let ch2 = xhtml_doc(
        "Two",
        r#"<link rel="stylesheet" type="text/css" href="../styles/book.css"/>"#,
        &body,
    );
    let meta = r#"<dc:title>Heading</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:heading</dc:identifier>"#;
    let manifest = r#"<item id="css" href="styles/book.css" media-type="text/css"/>
<item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/book.css", css),
        text_file("OEBPS/text/ch1.xhtml", &ch1),
        text_file("OEBPS/text/ch2.xhtml", &ch2),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open heading book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout heading book");
    let pages = layout_pages(&layout);
    assert_glyph_bounds(&pages, 420.0, 595.0);
    let first_text = page_text(&pages[0]);
    assert!(!first_text.trim().is_empty(), "page 0 must not be blank");
    assert!(first_text.contains("ChapterOneHeading"), "page 0 should start with first heading: {first_text:?}");
    let mut heading_pages = 0usize;
    for page in &pages {
        let text = page_text(page);
        if text.contains("KeepHeadingToken") {
            heading_pages += 1;
            assert!(
                text.contains("FollowingParagraphToken"),
                "heading left alone without its following paragraph: {text:?}"
            );
        }
    }
    assert!(heading_pages > 0, "heading page missing");
}

#[test]
fn child_margins_stay_inside_bordered_boxes_and_collapse_through_plain_ones() {
    let css = "p { margin: 20pt 0; text-indent: 0; font-size: 12pt; line-height: 1.5; }
p.flat { margin: 0; }
div { margin: 0; padding: 0; }
div.box { background-color: #cccccc; border-top: solid 1pt; border-bottom: solid 1pt; }
div.padonly { padding: 10pt 0; }
div.cap-outer { border-top: solid 1pt; border-bottom: solid 1pt; background-color: #dddddd; }
div.cap-mid { margin-top: 100pt; }
p.cap-inner { margin: 200pt 0 10pt 0; }
p.spacer { margin: 0; font-size: 12pt; line-height: 1.5; }
td { border: 1pt solid #333333; padding: 0; }
div.cellbox { background-color: #cccccc; padding: 1pt; }";
    let ch1 = xhtml_doc(
        "Margins",
        r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
        r#"<div class="box"><p>Top</p></div><p class="flat">AfterTop</p><p>Before</p><div class="box"><p>Middle</p></div>
<div><p>WrapA</p></div><div><p>WrapB</p></div><div><p>WrapC</p></div><p class="flat">Flat</p>"#,
    );
    // Chapter 2: nested large top margins at top of page respect the single 15% cap,
    // and padding-only containers without border/background keep symmetric child margins.
    let ch2 = xhtml_doc(
        "CapsAndPadding",
        r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
        r#"<div class="cap-outer"><div class="cap-mid"><p class="cap-inner">Capped</p></div></div>
<div class="padonly"><p>Padded</p></div><p class="flat">AfterPad</p>"#,
    );
    // Chapter 3: bordered box opening near page bottom moves cleanly to next page without
    // losing its first child's top margin.
    let mut ch3_body = String::new();
    for i in 0..27 {
        ch3_body.push_str(&format!("<p class=\"spacer\">Line {i}</p>"));
    }
    ch3_body.push_str(r#"<div class="box"><p>NextPageBox</p></div>"#);
    let ch3 = xhtml_doc(
        "PageBottomBox",
        r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
        &ch3_body,
    );
    // Chapter 4: shaded box with bottom margin inside a table cell does not overflow next row.
    let ch4 = xhtml_doc(
        "TableCellBox",
        r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
        r#"<table><tbody><tr><td><div class="cellbox"><p>CellA</p></div></td></tr><tr><td><p class="flat">CellB</p></td></tr></tbody></table>"#,
    );
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>Margins</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:margins</dc:identifier>"#,
        r#"<item id="css" href="book.css" media-type="text/css"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
<item id="ch3" href="ch3.xhtml" media-type="application/xhtml+xml"/>
<item id="ch4" href="ch4.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/><itemref idref="ch2"/><itemref idref="ch3"/><itemref idref="ch4"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/book.css", css),
        text_file("OEBPS/ch1.xhtml", &ch1),
        text_file("OEBPS/ch2.xhtml", &ch2),
        text_file("OEBPS/ch3.xhtml", &ch3),
        text_file("OEBPS/ch4.xhtml", &ch4),
    ]);
    let opts = base_layout_opts();
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open margins book");
    let layout = layout_epub(&book, &opts, fonts).expect("layout margins book");

    // Chapter 1: top-of-page & mid-page bordered boxes, no leaked bottom margin, plain collapse.
    let page0 = layout_page(&layout, 0).expect("ch1 page");
    let spans: Vec<(f32, f32)> = page0.blocks.iter().map(|b| (b.y_top, b.y_bottom)).collect();
    assert_eq!(spans.len(), 8, "one span per paragraph: {spans:?}");
    let boxes: Vec<(f32, f32)> = page0
        .cmds
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::FillRect { rect, .. } if rect.y1 - rect.y0 > 10.0 => Some((rect.y0, rect.y1)),
            _ => None,
        })
        .collect();
    assert_eq!(boxes.len(), 2, "one background per box: {boxes:?}");
    assert!(
        (boxes[0].0 - opts.margin_vertical_pt).abs() < 0.1,
        "first box starts at y_top without spurious margin: {}",
        boxes[0].0
    );
    for (shade, text) in [(boxes[0], spans[0]), (boxes[1], spans[3])] {
        let (above, below) = (text.0 - shade.0, shade.1 - text.1);
        assert!(
            (above - 21.0).abs() < 0.1,
            "margin and border above the text: {above}"
        );
        assert!(
            (below - 21.0).abs() < 0.1,
            "margin and border below the text: {below}"
        );
    }
    // AfterTop has margin 0 and div.box has margin 0, so it sits flush below boxes[0].
    assert!(
        (spans[1].0 - boxes[0].1).abs() < 0.1,
        "child bottom margin must not leak past bordered box: {} vs {}",
        spans[1].0,
        boxes[0].1
    );
    for pair in spans[4..].windows(2) {
        let gap = pair[1].0 - pair[0].1;
        assert!(
            (gap - 20.0).abs() < 0.1,
            "margins collapse through a plain wrapper: {gap}"
        );
    }

    // Chapter 2: single 15% cap across nested wrappers & symmetric padding-only box.
    let page1 = layout_page(&layout, 1).expect("ch2 page");
    let spans2: Vec<(f32, f32)> = page1.blocks.iter().map(|b| (b.y_top, b.y_bottom)).collect();
    assert_eq!(spans2.len(), 3, "ch2 spans: {spans2:?}");
    let content_h = opts.page_height_pt - 2.0 * opts.margin_vertical_pt;
    let cap_above = spans2[0].0 - (opts.margin_vertical_pt + 1.0);
    assert!(
        (cap_above - content_h * 0.15).abs() < 0.2,
        "nested top-of-page margins capped once to 15%: got {cap_above}, want {}",
        content_h * 0.15
    );
    let pad_above = spans2[1].0 - (spans2[0].1 + 11.0);
    let pad_below = spans2[2].0 - spans2[1].1;
    assert!(
        (pad_above - 30.0).abs() < 0.1 && (pad_below - 30.0).abs() < 0.1,
        "padding-only box keeps child margins symmetrically: above={pad_above}, below={pad_below}"
    );

    // Chapter 3: bordered box pushed from near page bottom to next page keeps top margin.
    let ch3_p2 = layout_page(&layout, 3).expect("ch3 second page");
    let ch3_spans: Vec<(f32, f32)> = ch3_p2.blocks.iter().map(|b| (b.y_top, b.y_bottom)).collect();
    let ch3_boxes: Vec<(f32, f32)> = ch3_p2
        .cmds
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::FillRect { rect, .. } if rect.y1 - rect.y0 > 10.0 => Some((rect.y0, rect.y1)),
            _ => None,
        })
        .collect();
    assert_eq!(ch3_boxes.len(), 1, "one box on ch3 page 2: {ch3_boxes:?}");
    assert_eq!(ch3_spans.len(), 1, "one span on ch3 page 2: {ch3_spans:?}");
    let above3 = ch3_spans[0].0 - ch3_boxes[0].0;
    let below3 = ch3_boxes[0].1 - ch3_spans[0].1;
    assert!(
        (above3 - 21.0).abs() < 0.1 && (below3 - 21.0).abs() < 0.1,
        "near-bottom box moved to next page keeps symmetric margins: above={above3}, below={below3}"
    );

    // Chapter 4: shaded box inside table cell does not paint past row 0 into row 1.
    let ch4_p = layout_page(&layout, 4).expect("ch4 table page");
    let cell_shade = ch4_p
        .cmds
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::FillRect { rect, color, .. }
                if rect.y1 - rect.y0 > 20.0 && color.0[0] == 0xcc =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .expect("cellbox background rect");
    let cell_b_top = ch4_p
        .glyphs
        .iter()
        .filter(|g| g.text == "B")
        .map(|g| g.rect.y0)
        .fold(f32::INFINITY, f32::min);
    assert!(
        cell_shade.y1 <= cell_b_top + 0.1,
        "shaded cellbox bottom ({}) must not overlap next table row ({cell_b_top})",
        cell_shade.y1
    );
}

#[test]
fn images_svg_cover_and_fxl_rtl() {
    let png_pixels: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
    ];
    let png = png_rgba_2x2(&png_pixels);
    let gif_palette: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
    let gif = gif_2x2(&gif_palette, [0, 1, 2, 3]);
    let gif_rgba: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];

    let cover_chapter = xhtml_doc(
        "Cover",
        "",
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 600 800" width="600" height="800"><image xlink:href="cover.png" x="0" y="0" width="600" height="800"/></svg>"#,
    );
    let images_chapter = xhtml_doc(
        "Images",
        "",
        r#"<h1>ImagesChapter</h1><p>PngWord</p><img src="../images/sample.png" alt="SamplePng"/><p>GifWord</p><img src="../images/sample.gif" alt="SampleGif"/>"#,
    );
    let meta = r#"<dc:title>Images</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:images</dc:identifier>"#;
    let manifest = r#"<item id="coverimg" href="text/cover.png" media-type="image/png" properties="cover-image"/>
<item id="cover" href="text/cover.xhtml" media-type="application/xhtml+xml"/>
<item id="samplepng" href="images/sample.png" media-type="image/png"/>
<item id="samplegif" href="images/sample.gif" media-type="image/gif"/>
<item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="cover"/><itemref idref="ch2"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/text/cover.xhtml", &cover_chapter),
        ("OEBPS/text/cover.png".to_string(), png.clone()),
        text_file("OEBPS/text/ch2.xhtml", &images_chapter),
        ("OEBPS/images/sample.png".to_string(), png.clone()),
        ("OEBPS/images/sample.gif".to_string(), gif),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open images book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts.clone()).expect("layout images book");
    let pages = layout_pages(&layout);
    assert_glyph_bounds(&pages, 420.0, 595.0);
    let keys = image_keys(&pages);
    let png_key = keys
        .iter()
        .find(|key| key.ends_with("sample.png"))
        .expect("PNG image key present")
        .clone();
    let gif_key = keys
        .iter()
        .find(|key| key.ends_with("sample.gif"))
        .expect("GIF image key present")
        .clone();
    let decoded_png = decode_image(&layout, &png_key).expect("decode PNG");
    assert_eq!((decoded_png.width, decoded_png.height), (2, 2));
    let png_rgba: &[u8] = &decoded_png.rgba;
    assert_eq!(png_rgba, &png_pixels[..]);
    let decoded_gif = decode_image(&layout, &gif_key).expect("decode GIF");
    assert_eq!((decoded_gif.width, decoded_gif.height), (2, 2));
    let gif_rgba_out: &[u8] = &decoded_gif.rgba;
    assert_eq!(gif_rgba_out, &gif_rgba[..]);
    let cover_rendered = pages.iter().any(|page| {
        !page.images.is_empty()
            && page.cmds.iter().any(|cmd| match cmd {
                DrawCmd::Image { image_key, .. } => image_key.contains("cover.png"),
                DrawCmd::InlineImage { .. } => true,
                _ => false,
            })
    });
    assert!(cover_rendered, "inline SVG cover image was not rendered: keys={keys:?}");

    // Fixed-layout RTL book with viewport, background image, and absolute positioning.
    let fxl_chapter = xhtml_doc(
        "Fixed",
        r#"<meta name="viewport" content="width=800, height=1200"/><link rel="stylesheet" type="text/css" href="../styles/fixed.css"/>"#,
        r#"<div class="box">FixedLayoutWord</div>"#,
    );
    let fxl_css = r#"body { background-image: url("../images/bg.png"); background-size: cover; }
.box { position: absolute; left: 100pt; top: 200pt; width: 400pt; height: 200pt; font-size: 20pt; }"#;
    let fxl_meta = r#"<dc:title>Fixed</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:fixed</dc:identifier><meta property="rendition:layout">pre-paginated</meta>"#;
    let fxl_manifest = r#"<item id="css" href="styles/fixed.css" media-type="text/css"/>
<item id="bg" href="images/bg.png" media-type="image/png"/>
<item id="ch1" href="text/fixed.xhtml" media-type="application/xhtml+xml"/>"#;
    let fxl_opf = opf_doc("3.0", fxl_meta, fxl_manifest, r#" page-progression-direction="rtl""#, r#"<itemref idref="ch1"/>"#);
    let fxl_epub = build_epub(vec![
        text_file("OEBPS/content.opf", &fxl_opf),
        text_file("OEBPS/styles/fixed.css", fxl_css),
        text_file("OEBPS/text/fixed.xhtml", &fxl_chapter),
        ("OEBPS/images/bg.png".to_string(), png.clone()),
    ]);
    let book = open_epub(fxl_epub, fonts.clone()).expect("open fixed-layout book");
    assert_eq!(book_meta(&book).progression, PageProgression::Rtl);
    assert!(book_is_fixed_layout(&book));
    assert!(!book_is_reflowable(&book));
    let layout = layout_epub(&book, &base_layout_opts(), fonts.clone()).expect("layout fixed-layout book");
    assert!(layout_is_fixed_layout(&layout));
    assert!(!layout_is_reflowable(&layout));
    assert_eq!(layout_progression(&layout), PageProgression::Rtl);
    let pages = layout_pages(&layout);
    assert_eq!(pages.len(), 1);
    let page = &pages[0];
    assert!(page.is_fxl);
    assert!((page.width - 600.0).abs() < 0.01, "FXL width {}", page.width);
    assert!((page.height - 900.0).abs() < 0.01, "FXL height {}", page.height);
    assert_glyph_bounds(&pages, 600.0, 900.0);
    assert!(!page.images.is_empty(), "background-image FXL page has no image rects");
    let text = page_text(page);
    assert!(text.contains("FixedLayoutWord"), "absolute positioned text missing: {text:?}");
    let positioned = page.glyphs.iter().find(|g| g.text.contains("FixedLayoutWord") || g.text.contains('F'));
    if let Some(glyph) = positioned {
        assert!(glyph.rect.x0 > 50.0 && glyph.rect.y0 > 100.0, "absolute position ignored: {:?}", glyph.rect);
    }
    let fxl_keys = image_keys(&pages);
    let bg_key = fxl_keys
        .iter()
        .find(|key| key.ends_with("bg.png"))
        .expect("background image key present")
        .clone();
    let decoded_bg = decode_image(&layout, &bg_key).expect("decode background PNG");
    assert_eq!((decoded_bg.width, decoded_bg.height), (2, 2));
    let bg_rgba: &[u8] = &decoded_bg.rgba;
    assert_eq!(bg_rgba, &png_pixels[..]);
}

#[test]
fn footnotes_and_note_preview() {
    let ch1 = xhtml_doc(
        "Notes",
        "",
        r##"<p>First word<a id="ref1" href="#fn1" epub:type="noteref" role="doc-noteref">1</a> second word<sup><a id="ref2" href="#fn2">2</a></sup> third<a href="#other" role="doc-link">doclink</a> fourth<a href="ch2.xhtml">nextlink</a>.</p>
<p id="other">Other target paragraph text.</p>
<aside id="fn1" epub:type="footnote"><p>Exact first note wording.</p><p role="doc-backlink"><a href="#ref1">back</a></p></aside>
<aside id="fn2" epub:type="endnote"><p>Exact second note wording. <a href="#ref2" role="doc-backlink">back</a></p></aside>"##,
    );
    let ch2 = xhtml_doc("Next", "", "<p>Next chapter text.</p>");
    let meta = r#"<dc:title>Notes</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:notes</dc:identifier>"#;
    let manifest = r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/ch1.xhtml", &ch1),
        text_file("OEBPS/ch2.xhtml", &ch2),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open notes book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout notes book");
    let pages = layout_pages(&layout);
    let mut found_first = false;
    let mut found_second = false;
    let mut checked_doc_link = false;
    let mut checked_toc_link = false;
    for (page_index, page) in pages.iter().enumerate() {
        for (link_index, link) in page.links.iter().enumerate() {
            match &link.target {
                LinkTarget::Internal { spine: 0, anchor: Some(anchor) } if anchor == "fn1" => {
                    found_first = true;
                    assert!(link.is_noteref, "epub:type noteref link not marked as noteref");
                    let preview = note_preview(&layout, page_index, link_index).expect("first note preview");
                    assert_eq!(normalize_ws(&preview.text), "Exact first note wording.");
                    assert!(!preview.text.contains("back"), "backlink junk leaked into note preview");
                }
                LinkTarget::Internal { spine: 0, anchor: Some(anchor) } if anchor == "fn2" => {
                    found_second = true;
                    assert!(link.is_noteref, "sup anchor link not marked as noteref");
                    let preview = note_preview(&layout, page_index, link_index).expect("second note preview");
                    assert_eq!(normalize_ws(&preview.text), "Exact second note wording.");
                    assert!(!preview.text.contains("back"), "backlink junk leaked into note preview");
                }
                LinkTarget::Internal { spine: 0, anchor: Some(anchor) } if anchor == "other" => {
                    checked_doc_link = true;
                    assert!(!link.is_noteref);
                    assert!(note_preview(&layout, page_index, link_index).is_none(), "doc-link must not preview a note");
                }
                LinkTarget::Internal { spine: 1, .. } => {
                    checked_toc_link = true;
                    assert!(!link.is_noteref);
                    assert!(note_preview(&layout, page_index, link_index).is_none(), "TOC link must not preview a note");
                }
                _ => {}
            }
        }
    }
    assert!(found_first, "noteref link to fn1 missing");
    assert!(found_second, "sup link to fn2 missing");
    assert!(checked_doc_link, "doc-link missing");
    assert!(checked_toc_link, "TOC link missing");
}

fn lazy_fixture() -> (Vec<u8>, usize) {
    let mut files = Vec::new();
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut total = 0usize;
    for ch in 0..32 {
        let mut body = String::from("<h1>LazyChapter</h1>");
        for para in 0..6 {
            body.push_str("<p>");
            for word in 0..100 {
                if word > 0 {
                    body.push(' ');
                }
                body.push_str(&format!("c{ch}p{para}w{word}"));
            }
            body.push_str(".</p>");
        }
        let doc = xhtml_doc("Lazy", "", &body);
        total += doc.len();
        let name = format!("ch{ch}.xhtml");
        files.push(text_file(&format!("OEBPS/{name}"), &doc));
        manifest.push_str(&format!(r#"<item id="ch{ch}" href="{name}" media-type="application/xhtml+xml"/>"#));
        spine.push_str(&format!(r#"<itemref idref="ch{ch}"/>"#));
    }
    let meta = r#"<dc:title>Lazy</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:lazy</dc:identifier>"#;
    let opf = opf_doc("3.0", meta, &manifest, "", &spine);
    files.push(text_file("OEBPS/content.opf", &opf));
    (build_epub(files), total)
}

#[test]
fn lazy_pagination_and_settle() {
    let (epub, total) = lazy_fixture();
    assert!(total > 128 * 1024, "fixture must exceed 128 KiB uncompressed, got {total}");
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open lazy book");
    let mut opts = base_layout_opts();
    opts.eager = false;
    let lazy = layout_epub(&book, &opts, fonts.clone()).expect("layout lazy");
    assert!(
        matches!(layout_pagination_state(&lazy), PaginationState::Provisional { .. }),
        "lazy layout must start Provisional"
    );
    if let PaginationState::Provisional { laid_out, total_spine } = layout_pagination_state(&lazy) {
        assert_eq!(total_spine, 32);
        assert!(laid_out < total_spine, "lazy layout should not lay out every spine item");
    }
    let before = page_count(&lazy);
    assert!(before > 0);
    let probe_pages = before.min(40);
    for index in 0..probe_pages {
        assert!(layout_page(&lazy, index).is_some(), "missing lazy page {index}");
        assert_eq!(page_count(&lazy), before, "page_count changed while reading page {index}");
    }
    assert!(layout_page(&lazy, before - 1).is_some(), "missing last lazy page");
    assert_eq!(page_count(&lazy), before, "page_count changed while reading the last page");
    let exact = settle_epub(&lazy).expect("settle pagination").expect("settle returns Some(exact)");
    assert_eq!(layout_pagination_state(&exact), PaginationState::Exact);
    assert!(page_count(&exact) > 0);
    let mut eager_opts = base_layout_opts();
    eager_opts.eager = true;
    let eager = layout_epub(&book, &eager_opts, fonts).expect("layout eager");
    assert_eq!(layout_pagination_state(&eager), PaginationState::Exact);
    assert_eq!(page_count(&exact), page_count(&eager), "settled page count must match eager layout");
}

#[test]
fn rtl_bidi_paragraph() {
    let body = r#"<p dir="rtl">שלום عالم 12345</p>"#;
    let chapter = xhtml_doc("Rtl", "", body);
    let meta = r#"<dc:title>Rtl</dc:title><dc:language>he</dc:language><dc:identifier id="pub-id">urn:isbn:rtl</dc:identifier>"#;
    let manifest = r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#;
    let opf = opf_doc("3.0", meta, manifest, "", r#"<itemref idref="ch1"/>"#);
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/ch1.xhtml", &chapter),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open RTL book");
    let mut opts = base_layout_opts();
    opts.align = LayoutAlign::Start;
    opts.publisher_styles = false;
    let layout = layout_epub(&book, &opts, fonts).expect("layout RTL paragraph");
    let pages = layout_pages(&layout);
    assert_glyph_bounds(&pages, 420.0, 595.0);
    let page = &pages[0];
    assert!(!page.glyphs.is_empty(), "RTL paragraph produced no glyphs");
    let min_x0 = page.glyphs.iter().map(|g| g.rect.x0).fold(f32::INFINITY, f32::min);
    let max_x1 = page.glyphs.iter().map(|g| g.rect.x1).fold(f32::NEG_INFINITY, f32::max);
    assert!(min_x0.is_finite() && max_x1.is_finite());
    assert!(max_x1 >= page.width * 0.6, "RTL Start paragraph is not right aligned: max_x1={max_x1}");
    assert!(min_x0 >= page.width * 0.2, "RTL Start paragraph appears left aligned: min_x0={min_x0}");
}


fn page_text(page: &PageLayout) -> String {
    let mut out = String::new();
    for glyph in &page.glyphs {
        out.push_str(&glyph.text);
    }
    out
}

fn pages_text(pages: &[PageLayout]) -> String {
    pages.iter().map(page_text).collect::<Vec<_>>().join("\n")
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn image_keys(pages: &[PageLayout]) -> Vec<String> {
    let mut keys = Vec::new();
    for page in pages {
        for cmd in &page.cmds {
            if let DrawCmd::Image { image_key, .. } = cmd {
                keys.push(image_key.clone());
            }
        }
    }
    keys
}

fn assert_shaped_with_outline(layout: &EpubLayout, expected_word: &str) {
    let pages = layout_pages(layout);
    let text = pages_text(&pages);
    assert!(text.contains(expected_word), "missing shaped word {expected_word:?} in {text:?}");
    let mut outline_elements = 0usize;
    for page in &pages {
        for cmd in &page.cmds {
            if let DrawCmd::GlyphRun { font_id, glyphs, .. } = cmd {
                for glyph in glyphs {
                    outline_elements = outline_elements.max(outline_element_count(layout, *font_id, glyph.gid));
                }
            }
        }
    }
    assert!(outline_elements > 0, "embedded font produced no glyph outline for {expected_word:?}");
}

#[test]
fn justified_paragraph_no_single_word_lines() {
    let words = [
        "harbour", "lantern", "meadow", "orchard", "pebble", "quartz", "river", "silver",
        "timber", "valley", "window", "yellow", "basket", "candle", "dolphin", "ember",
        "forest", "garden", "harbor", "island", "jungle", "kettle", "lemon", "marble",
        "needle", "orange", "pencil", "quiver", "ribbon", "saddle", "temple", "umbrella",
        "violet", "willow", "yogurt", "zephyr", "anchor", "bridge", "copper", "dynamo",
    ];
    assert_eq!(words.len(), 40);
    let paragraph = words.join(" ");
    let chapter = xhtml_doc("Justify", "", &format!("<p>{paragraph}</p>"));
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>Justify</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:justify</dc:identifier>"#,
        r#"<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/ch1.xhtml", &chapter),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("open justified book");
    let mut opts = base_layout_opts();
    opts.align = LayoutAlign::Justify;
    let layout = layout_epub(&book, &opts, fonts).expect("layout justified book");
    let pages = layout_pages(&layout);
    assert_eq!(pages.len(), 1, "40-word justified paragraph should fit one page");
    let page = &pages[0];
    let mut glyphs: Vec<_> = page.glyphs.iter().filter(|glyph| !glyph.invisible).collect();
    glyphs.sort_by(|a, b| {
        let ay = (a.rect.y0 + a.rect.y1) * 0.5;
        let by = (b.rect.y0 + b.rect.y1) * 0.5;
        ay.total_cmp(&by).then_with(|| a.rect.x0.total_cmp(&b.rect.x0))
    });
    let mut lines: Vec<(f32, String)> = Vec::new();
    for glyph in glyphs {
        let center_y = (glyph.rect.y0 + glyph.rect.y1) * 0.5;
        match lines.last_mut() {
            Some((line_y, text)) if (center_y - *line_y).abs() <= glyph.size * 0.5 => {
                text.push_str(&glyph.text);
            }
            _ => lines.push((center_y, glyph.text.clone())),
        }
    }
    let total_words: usize = lines.iter().map(|(_, text)| text.split_whitespace().count()).sum();
    assert_eq!(total_words, 40, "justified paragraph dropped or added words: {lines:?}");
    assert!(lines.len() <= 10, "justified paragraph wrapped into {} lines: {:?}", lines.len(), lines);
    assert!(lines.len() > 1, "justified paragraph did not wrap");
    for (index, (_, text)) in lines.iter().enumerate() {
        if index + 1 < lines.len() {
            let count = text.split_whitespace().count();
            assert!(
                count > 1,
                "non-final justified line {index} has only {count} word(s): {text:?}"
            );
        }
    }
}

#[test]
fn css_selector_list_and_nested_svg_bounds() {
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());

    // (i) 500 comma-separated selectors sharing a ~2 KiB declaration block.
    let selectors = (0..500).map(|index| format!(".s{index}")).collect::<Vec<_>>().join(",");
    let mut declarations = String::from("color:#112233;");
    while declarations.len() < 2048 {
        declarations.push_str("margin:0;");
    }
    let css = format!("{selectors}{{{declarations}}}");
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>Selectors</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:selectors</dc:identifier>"#,
        r#"<item id="css" href="styles/big.css" media-type="text/css"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let styled_chapter = xhtml_doc(
        "Selectors",
        r#"<link rel="stylesheet" type="text/css" href="styles/big.css"/>"#,
        r#"<p class="s0">SelectorListWord</p>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/big.css", &css),
        text_file("OEBPS/ch1.xhtml", &styled_chapter),
    ]);
    let book = open_epub_limits(epub, Limits::TEST, fonts.clone()).expect("open selector-list book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts.clone()).expect("layout selector-list book");
    assert!(pages_text(&layout_pages(&layout)).contains("SelectorListWord"));

    // (ii) Self-referencing nested SVG with a DTD entity and query-string image refs.
    let png_pixels: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
    ];
    let png = png_rgba_2x2(&png_pixels);
    let mut svg = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200" viewBox="0 0 200 200"><desc>&xxe;</desc>"#,
    );
    for _ in 0..8 {
        svg.push_str(r#"<image href="a.svg" x="0" y="0" width="20" height="20"/>"#);
    }
    for index in 1..=20 {
        svg.push_str(&format!(
            r#"<image href="img.png?{index}" x="0" y="0" width="8" height="8"/>"#
        ));
    }
    svg.push_str("</svg>");
    let svg_chapter = xhtml_doc(
        "NestedSvg",
        "",
        r#"<p>NestedSvgWord</p><img src="../images/a.svg" alt="NestedSvg"/>"#,
    );
    let svg_opf = opf_doc(
        "3.0",
        r#"<dc:title>NestedSvg</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:nestedsvg</dc:identifier>"#,
        r#"<item id="svg" href="images/a.svg" media-type="image/svg+xml"/>
<item id="png" href="images/img.png" media-type="image/png"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let svg_epub = build_epub(vec![
        text_file("OEBPS/content.opf", &svg_opf),
        text_file("OEBPS/images/a.svg", &svg),
        ("OEBPS/images/img.png".to_string(), png),
        text_file("OEBPS/ch1.xhtml", &svg_chapter),
    ]);
    let book = open_epub_limits(svg_epub, Limits::TEST, fonts.clone()).expect("open nested SVG book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout nested SVG book");
    let pages = layout_pages(&layout);
    let text = pages_text(&pages);
    assert!(text.contains("NestedSvgWord"), "nested SVG chapter text missing: {text:?}");
    assert!(!text.contains("root:"), "DTD entity leaked external file contents");
}

#[test]
fn duplicate_class_selector_and_attribute_are_bounded() {
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let mut css = String::new();
    let repeated_selector = ".a".repeat(500);
    for _ in 0..100 {
        css.push_str(&repeated_selector);
        css.push_str("{color:#0000ff;}");
    }
    css.push_str(".b.b{color:#00ff00;}.b{color:#ff0000;}.c.d{color:#ff00ff;}");
    let classes = "a ".repeat(5000);
    let chapter = xhtml_doc(
        "DuplicateClasses",
        r#"<link rel="stylesheet" type="text/css" href="styles/book.css"/>"#,
        &format!(
            r#"<p class="{classes}">DuplicateClassWord</p><p class="b b">RepeatedClassWord</p><p class="c d">MultiClassWord</p>"#
        ),
    );
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>DuplicateClasses</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:dupclasses</dc:identifier>"#,
        r#"<item id="css" href="styles/book.css" media-type="text/css"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/book.css", &css),
        text_file("OEBPS/ch1.xhtml", &chapter),
    ]);
    let book = open_epub(epub, fonts.clone()).expect("open duplicate-class book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout duplicate-class book");
    let pages = layout_pages(&layout);
    let text = pages_text(&pages);
    assert!(text.contains("DuplicateClassWord"), "duplicate-class text missing: {text:?}");
    assert!(text.contains("RepeatedClassWord"), "repeated-class text missing: {text:?}");
    assert!(text.contains("MultiClassWord"), "multi-class text missing: {text:?}");
    let has_color = |expected: Color| {
        pages.iter().any(|page| {
            page.cmds.iter().any(|cmd| {
                matches!(cmd, DrawCmd::GlyphRun { color, .. } if *color == expected)
            })
        })
    };
    assert!(has_color(Color::rgb(0, 0, 255)), "repeated-class selector did not apply");
    assert!(has_color(Color::rgb(0, 255, 0)), "repeated class specificity did not beat .b");
    assert!(!has_color(Color::rgb(255, 0, 0)), "lower-specificity .b won over .b.b");
    assert!(has_color(Color::rgb(255, 0, 255)), "multi-class selector did not apply");
}

#[test]
fn adversarial_combinators_are_bounded() {
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let css = "x ~ p ~ p ~ p ~ p ~ p ~ p ~ p { color: #ff0000; }
x div div div div div div div { color: #ff0000; }
h1 ~ p { color: #00ff00; }
div p { color: #0000ff; }";
    let mut body = String::from("<h1>SiblingHeading</h1><p>SiblingTarget</p>");
    for index in 0..120 {
        body.push_str(&format!("<p>Sibling{index}</p>"));
    }
    for _ in 0..50 {
        body.push_str("<div>");
    }
    body.push_str("<p>NestedTarget</p>");
    for _ in 0..50 {
        body.push_str("</div>");
    }
    for _ in 0..120 {
        body.push_str("<div>");
    }
    body.push_str("<p>DeepClamped</p>");
    for _ in 0..120 {
        body.push_str("</div>");
    }
    let chapter = xhtml_doc(
        "AdversarialSelectors",
        r#"<link rel="stylesheet" type="text/css" href="styles/book.css"/>"#,
        &body,
    );
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>AdversarialSelectors</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:advselectors</dc:identifier>"#,
        r#"<item id="css" href="styles/book.css" media-type="text/css"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        text_file("OEBPS/styles/book.css", css),
        text_file("OEBPS/ch1.xhtml", &chapter),
    ]);
    let book = open_epub(epub, fonts.clone()).expect("open adversarial-selector book");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout adversarial-selector book");
    let pages = layout_pages(&layout);
    let text = pages_text(&pages);
    assert!(text.contains("SiblingTarget"), "sibling text missing: {text:?}");
    assert!(text.contains("Sibling119"), "last sibling text missing: {text:?}");
    assert!(text.contains("NestedTarget"), "nested text missing: {text:?}");
    let has_color = |expected: Color| {
        pages.iter().any(|page| {
            page.cmds.iter().any(|cmd| {
                matches!(cmd, DrawCmd::GlyphRun { color, .. } if *color == expected)
            })
        })
    };
    assert!(has_color(Color::rgb(0, 255, 0)), "h1 ~ p did not match");
    assert!(has_color(Color::rgb(0, 0, 255)), "div p did not match");
    assert!(!has_color(Color::rgb(255, 0, 0)), "unmatched adversarial selector applied");
}

#[test]
fn jpeg_decode_without_hint_keeps_full_res() {
    let jpeg = jpeg_16x16();
    let chapter = xhtml_doc(
        "Jpeg",
        "",
        r#"<p>JpegWord</p><img src="../images/photo.jpg" alt="Photo"/>"#,
    );
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>Jpeg</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:jpeg</dc:identifier>"#,
        r#"<item id="photo" href="images/photo.jpg" media-type="image/jpeg"/>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>"#,
        "",
        r#"<itemref idref="ch1"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        ("OEBPS/images/photo.jpg".to_string(), jpeg),
        text_file("OEBPS/ch1.xhtml", &chapter),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts).expect("open JPEG book");
    let decoded = book
        .decode_image("OEBPS/images/photo.jpg", None, None)
        .expect("decode JPEG without hint");
    assert_eq!(
        (decoded.width, decoded.height),
        (16, 16),
        "JPEG without a max-dimension hint was downscaled to {}x{}",
        decoded.width,
        decoded.height
    );
    assert_eq!(decoded.rgba.len(), 16 * 16 * 4);
}

#[test]
fn drm_weak_rights_allows_raster_spine_cover() {
    let png_pixels: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
    ];
    let png = png_rgba_2x2(&png_pixels);
    let opf = opf_doc(
        "3.0",
        r#"<dc:title>WeakRaster</dc:title><dc:language>en</dc:language><dc:identifier id="pub-id">urn:isbn:weak-raster</dc:identifier>"#,
        r#"<item id="cover" href="images/cover.png" media-type="image/png" properties="cover-image"/>"#,
        "",
        r#"<itemref idref="cover"/>"#,
    );
    let epub = build_epub(vec![
        text_file("OEBPS/content.opf", &opf),
        ("OEBPS/images/cover.png".to_string(), png),
        text_file(
            "META-INF/rights.xml",
            r#"<?xml version="1.0" encoding="utf-8"?><rights><kdrm><timestamp>2026-12-29T00:00:00Z</timestamp></kdrm></rights>"#,
        ),
    ]);
    let fonts: Arc<dyn FontProvider> = Arc::new(TestFonts::new());
    let book = open_epub(epub, fonts.clone()).expect("weak rights raster spine must open");
    let layout = layout_epub(&book, &base_layout_opts(), fonts).expect("layout raster spine cover");
    assert!(!layout_pages(&layout).is_empty());
}

// ---------------------------------------------------------------------------
// Obfuscation helpers
// ---------------------------------------------------------------------------

fn xor_prefix(bytes: &mut [u8], key: &[u8], max_prefix: usize) {
    if key.is_empty() {
        return;
    }
    for (index, byte) in bytes.iter_mut().take(max_prefix).enumerate() {
        *byte ^= key[index % key.len()];
    }
}

fn idpf_obfuscate(font: &[u8], identifier: &str) -> Vec<u8> {
    let cleaned: Vec<u8> = identifier
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    let mut hasher = Sha1::new();
    hasher.update(&cleaned);
    let digest = hasher.finalize();
    let key = digest.as_slice();
    let mut out = font.to_vec();
    xor_prefix(&mut out, key, 1040);
    out
}

fn legacy_uuid_obfuscate(font: &[u8], identifier: &str) -> Vec<u8> {
    let filtered: String = identifier
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !matches!(c, '{' | '}' | '-'))
        .collect();
    let rest = match filtered.get(..9) {
        Some(prefix) if prefix.eq_ignore_ascii_case("urn:uuid:") => &filtered[9..],
        _ => filtered.as_str(),
    };
    assert_eq!(rest.len(), 32);
    let bytes = rest.as_bytes();
    let mut key = [0u8; 16];
    for index in 0..16 {
        let high = (bytes[index * 2] as char).to_digit(16).expect("hex high") as u8;
        let low = (bytes[index * 2 + 1] as char).to_digit(16).expect("hex low") as u8;
        key[index] = (high << 4) | low;
    }
    let mut out = font.to_vec();
    xor_prefix(&mut out, &key, 1024);
    out
}
