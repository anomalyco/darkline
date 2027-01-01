//! Tear property tests for the native EPUB format plugin: adversarial in-memory EPUB 2/3
//! documents opened, reflowed, searched, rendered, themed, annotated, converted, gated and
//! bounded through the shared core.
//!
//! Planted bugs (all real mutations of the path under test):
//! - `epub-drop-word` (default) drops a marker word from the text layer;
//! - `epub-table-clip` shifts a table glyph box past the page width;
//! - `epub-anchor-drift` returns a different page when locating a reflowed anchor;
//! - `epub-drm-false-positive` rejects a font-obfuscated EPUB as DRM-protected;
//! - `epub-drm-ignored` reports DRM-encrypted spines with the wrong error kind;
//! - `epub-disabled-ignored` opens EPUB even when the registry has it disabled;
//! - `epub-theme-keep-images-ignored` renders the keep-images night theme as inverted night;
//! - `epub-gpu-theme-mismatch` draws the GPU scene with Original while the CPU uses the theme;
//! - `epub-convert-loses-text` converts to PDF with the text layer off;
//! - `epub-note-preview-dropped` returns no preview for a footnote link;
//! - `epub-box-margin-dropped` drops child bottom margins inside bordered quote boxes.
use flate2::Compression;
use flate2::write::ZlibEncoder;
use reader_core::formats::epub::EpubFormatPlugin;
use reader_core::{
    Backend, Bitmap, CancelToken, DocInfo, DocLocation, DocSource, Document, Error, ErrorKind,
    FormatCapabilities, FormatId, FormatMeta, FormatPlugin, FormatRegistry, Granularity,
    LinkTarget, OpenOptions, OutlineItem, PageContent, PageLink, PageTheme, PaginationMode,
    PaginationState, PixelRect, Rasterizer, RawGlyph, ReflowAlign, ReflowFont, ReflowOptions,
    RenderRequest, SearchOptions, Selection, Size, TextSource,
};
use reader_format_epub::{
    EpubBook, Error as EpubError, FontFace as EpubFontFace, FontProvider as EpubFontProvider,
    GenericFamily as EpubGenericFamily, LayoutOptions as EpubLayoutOptions, Limits as EpubLimits,
};
use reader_ops::convert::{ConvertOptions, to_pdf};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const HOST: &str = "format-epub";
const BUG: &str = "epub-drop-word";
const TABLE_BUG: &str = "epub-table-clip";
const ANCHOR_BUG: &str = "epub-anchor-drift";
const DRM_FALSE_BUG: &str = "epub-drm-false-positive";
const DRM_IGNORED_BUG: &str = "epub-drm-ignored";
const DISABLED_BUG: &str = "epub-disabled-ignored";
const THEME_KEEP_BUG: &str = "epub-theme-keep-images-ignored";
const GPU_THEME_BUG: &str = "epub-gpu-theme-mismatch";
const CONVERT_BUG: &str = "epub-convert-loses-text";
const NOTE_BUG: &str = "epub-note-preview-dropped";
const BOX_MARGIN_BUG: &str = "epub-box-margin-dropped";
const MAX_STEPS: usize = 8;
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];
const CONTAINER_XML: &str = "<?xml version=\"1.0\"?>\n<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bug {
    None,
    DropWord,
    TableClip,
    AnchorDrift,
    DrmFalsePositive,
    DrmIgnored,
    DisabledIgnored,
    ThemeKeepImagesIgnored,
    GpuThemeMismatch,
    ConvertLosesText,
    NotePreviewDropped,
    BoxMarginDropped,
}

impl Bug {
    fn named(name: Option<&str>) -> Self {
        match name {
            Some(BUG) => Self::DropWord,
            Some(TABLE_BUG) => Self::TableClip,
            Some(ANCHOR_BUG) => Self::AnchorDrift,
            Some(DRM_FALSE_BUG) => Self::DrmFalsePositive,
            Some(DRM_IGNORED_BUG) => Self::DrmIgnored,
            Some(DISABLED_BUG) => Self::DisabledIgnored,
            Some(THEME_KEEP_BUG) => Self::ThemeKeepImagesIgnored,
            Some(GPU_THEME_BUG) => Self::GpuThemeMismatch,
            Some(CONVERT_BUG) => Self::ConvertLosesText,
            Some(NOTE_BUG) => Self::NotePreviewDropped,
            Some(BOX_MARGIN_BUG) => Self::BoxMarginDropped,
            _ => Self::None,
        }
    }

    fn wraps_backend(self) -> bool {
        matches!(
            self,
            Self::DropWord | Self::TableClip | Self::AnchorDrift | Self::NotePreviewDropped
        )
    }
}

fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ThemeSpec {
    Original,
    Sepia,
    Sage,
    Night(bool),
    Custom {
        paper: [u8; 3],
        ink: [u8; 3],
        keep: bool,
    },
}

impl ThemeSpec {
    fn theme(self) -> PageTheme {
        match self {
            Self::Original => PageTheme::Original,
            Self::Sepia => PageTheme::Sepia,
            Self::Sage => PageTheme::Sage,
            Self::Night(keep) => PageTheme::dark(keep),
            Self::Custom { paper, ink, keep } => PageTheme::custom(paper, ink, keep),
        }
    }
}

fn theme_specs() -> Vec<ThemeSpec> {
    vec![
        ThemeSpec::Original,
        ThemeSpec::Sepia,
        ThemeSpec::Sage,
        ThemeSpec::Night(true),
        ThemeSpec::Night(false),
        ThemeSpec::Custom {
            paper: [0xFA, 0xF4, 0xE8],
            ink: [0x3B, 0x30, 0x26],
            keep: true,
        },
        ThemeSpec::Custom {
            paper: [0x1E, 0x22, 0x2A],
            ink: [0xDC, 0xE2, 0xEC],
            keep: false,
        },
    ]
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    OpenCore,
    Reflow { variant: u8 },
    SearchSelect,
    RenderTheme { theme: ThemeSpec, scale: u8 },
    GpuParity,
    NotesOutlineLinks,
    ConvertRoundTrip,
    SecurityDrm,
    DisabledFormat,
    SecurityBounds,
    BoxMargins { variant: u8 },
}

// ---- In-memory archive, raster and font builders --------------------------------------------

fn zip_book_modes(files: Vec<(String, Vec<u8>, bool)>) -> Vec<u8> {
    let mut entries = vec![
        (
            "mimetype".to_string(),
            b"application/epub+zip".to_vec(),
            false,
        ),
        (
            "META-INF/container.xml".to_string(),
            CONTAINER_XML.as_bytes().to_vec(),
            true,
        ),
    ];
    entries.extend(files);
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

fn zip_book(files: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    zip_book_modes(
        files
            .into_iter()
            .map(|(name, data)| (name, data, true))
            .collect(),
    )
}

fn xhtml_doc(title: &str, attrs: &str, head_extra: &str, body: &str) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out.push_str(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"",
    );
    out.push_str(attrs);
    out.push_str("><head><title>");
    out.push_str(title);
    out.push_str("</title><meta charset=\"utf-8\"/>");
    out.push_str(head_extra);
    out.push_str("</head><body>");
    out.push_str(body);
    out.push_str("</body></html>");
    out
}

fn opf_doc(
    version: &str,
    metadata: &str,
    manifest: &str,
    spine_attrs: &str,
    spine: &str,
) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"{version}\" unique-identifier=\"pub-id\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">{metadata}</metadata><manifest>{manifest}</manifest><spine{spine_attrs}>{spine}</spine></package>"
    )
}

const WORDS: [&str; 16] = [
    "amber", "brisk", "canyon", "dusk", "ember", "falcon", "garnet", "harbor", "island", "jasper",
    "lagoon", "meadow", "nectar", "orchard", "quartz", "velvet",
];

fn filler(seed: u64, salt: u64, words: usize) -> String {
    let mut out = String::new();
    for i in 0..words {
        if i > 0 {
            out.push(' ');
        }
        let z = mix64(seed ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (i as u64 + 1));
        out.push_str(WORDS[(z as usize) % WORDS.len()]);
    }
    out
}

fn uuid_from_seed(seed: u64) -> String {
    let hi = mix64(seed.wrapping_add(0x1234_5678));
    let lo = mix64(seed.wrapping_add(0x8765_4321));
    format!(
        "urn:uuid:{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        (hi >> 16) & 0xFFFF,
        hi & 0xFFFF,
        (lo >> 48) & 0xFFFF,
        lo & 0xFFFF_FFFF_FFFF
    )
}

fn png_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(pixels).expect("png pixels");
        writer.finish().expect("png finish");
    }
    out
}

fn gradient_png(seed: u64) -> Vec<u8> {
    let w = 48u32;
    let h = 32u32;
    let off = (seed % 23) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let r = (25 + (x as i32) * 4 + off).clamp(0, 255) as u8;
            let g = (35 + (y as i32) * 6 + off / 2).clamp(0, 255) as u8;
            let b = (215 - (x as i32) * 2 + off).clamp(0, 255) as u8;
            let i = ((y * w + x) * 4) as usize;
            pixels[i] = r;
            pixels[i + 1] = g;
            pixels[i + 2] = b;
            pixels[i + 3] = 255;
        }
    }
    png_rgba(w, h, &pixels)
}

fn cover_png(seed: u64) -> Vec<u8> {
    let w = 32u32;
    let h = 32u32;
    let off = (seed % 17) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let r = (20 + (y as i32) * 6 + off).clamp(0, 255) as u8;
            let g = (40 + (x as i32) * 5 + off).clamp(0, 255) as u8;
            let b = (180 + (y as i32) * 2).clamp(0, 255) as u8;
            let i = ((y * w + x) * 4) as usize;
            pixels[i] = r;
            pixels[i + 1] = g;
            pixels[i + 2] = b;
            pixels[i + 3] = 255;
        }
    }
    png_rgba(w, h, &pixels)
}

fn gif_2x2() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&[2, 0, 2, 0, 0x80, 0, 0]);
    out.extend_from_slice(&[12, 20, 30, 200, 40, 30, 30, 180, 60, 40, 60, 220]);
    out.push(0x2C);
    out.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0, 0]);
    out.push(2);
    let mut acc = 0u32;
    let mut nbits = 0u32;
    let mut packed = Vec::new();
    for code in [4u16, 0, 1, 2, 3, 5] {
        acc |= u32::from(code) << nbits;
        nbits += 3;
        while nbits >= 8 {
            packed.push((acc & 0xFF) as u8);
            acc >>= 8;
            nbits -= 8;
        }
    }
    if nbits > 0 {
        packed.push((acc & 0xFF) as u8);
    }
    out.push(packed.len() as u8);
    out.extend_from_slice(&packed);
    out.push(0);
    out.push(0x3B);
    out
}

// ---- Deterministic synthetic TrueType font and WOFF1 writer --------------------------------

fn font_chars() -> Vec<char> {
    let mut chars: Vec<char> = (0x20u32..=0x7E).filter_map(char::from_u32).collect();
    for cp in [
        0x00A0u32, 0x00E9, 0x2013, 0x2014, 0x2018, 0x2019, 0x201C, 0x201D,
    ] {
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
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rem = chunks.remainder();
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
        .filter_map(|(i, &ch)| {
            u16::try_from(ch as u32)
                .ok()
                .map(|code| (code, (i + 1) as u16))
        })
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
    for value in [glyph_count as u16, 4, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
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
        let table_off =
            u32::from_be_bytes([ttf[off + 8], ttf[off + 9], ttf[off + 10], ttf[off + 11]]) as usize;
        let len = u32::from_be_bytes([ttf[off + 12], ttf[off + 13], ttf[off + 14], ttf[off + 15]])
            as usize;
        tables.push((tag, ttf[table_off..table_off + len].to_vec()));
    }
    tables
}

fn woff1_from_ttf(ttf: &[u8]) -> Vec<u8> {
    let mut tables = sfnt_tables(ttf);
    tables.sort_by_key(|t| t.0);
    let n = tables.len();
    let total_sfnt_size = 12
        + 16 * n
        + tables
            .iter()
            .map(|(_, data)| round4(data.len()))
            .sum::<usize>();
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
    let hex: String = identifier
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    let bytes = hex.as_bytes();
    if bytes.len() < 32 {
        return font.to_vec();
    }
    let mut key = [0u8; 16];
    for index in 0..16 {
        let high = (bytes[index * 2] as char).to_digit(16).expect("hex high") as u8;
        let low = (bytes[index * 2 + 1] as char)
            .to_digit(16)
            .expect("hex low") as u8;
        key[index] = (high << 4) | low;
    }
    let mut out = font.to_vec();
    xor_prefix(&mut out, &key, 1024);
    out
}

struct EpubTestFonts {
    face: EpubFontFace,
}

impl EpubTestFonts {
    fn new() -> Self {
        let shared: reader_format_epub::SharedBytes = Arc::new(synthetic_font().to_vec());
        Self { face: (shared, 0) }
    }
}

impl EpubFontProvider for EpubTestFonts {
    fn family(&self, _name: &str, _bold: bool, _italic: bool) -> Option<EpubFontFace> {
        Some(self.face.clone())
    }
    fn generic(
        &self,
        _family: EpubGenericFamily,
        _bold: bool,
        _italic: bool,
    ) -> Option<EpubFontFace> {
        Some(self.face.clone())
    }
    fn covering(&self, _ch: char, _script: [u8; 4], _lang: Option<&str>) -> Option<EpubFontFace> {
        Some(self.face.clone())
    }
}

fn open_under_limits(bytes: Vec<u8>, limits: EpubLimits) -> Result<(), EpubError> {
    let provider: Arc<dyn EpubFontProvider> = Arc::new(EpubTestFonts::new());
    let shared: reader_format_epub::SharedBytes = Arc::new(bytes);
    let book = EpubBook::open(shared, limits, provider, None)?;
    let _layout = book.layout(&EpubLayoutOptions::default(), None)?;
    Ok(())
}

// ---- Planted faults ------------------------------------------------------------------------

fn is_obfuscated_font_epub(bytes: &[u8]) -> bool {
    let mut archive = match zip::ZipArchive::new(Cursor::new(bytes)) {
        Ok(a) => a,
        Err(_) => return false,
    };
    let Ok(mut file) = archive.by_name("META-INF/encryption.xml") else {
        return false;
    };
    let mut text = String::new();
    if file.read_to_string(&mut text).is_err() {
        return false;
    }
    let has_uri = text.contains("http://www.idpf.org/2008/embedding")
        || text.contains("http://ns.adobe.com/pdf/enc#RC");
    let has_page = text.contains(".xhtml") || text.contains(".html");
    has_uri && !has_page
}

struct FaultPlugin {
    bug: Bug,
}

impl FormatPlugin for FaultPlugin {
    fn meta(&self) -> &'static FormatMeta {
        EpubFormatPlugin::new().meta()
    }
    fn probe(&self, bytes: &[u8], ext: Option<&str>) -> u8 {
        EpubFormatPlugin::new().probe(bytes, ext)
    }
    fn open(&self, source: DocSource, opts: &OpenOptions) -> reader_core::Result<Box<dyn Backend>> {
        if self.bug == Bug::DrmFalsePositive && is_obfuscated_font_epub(source.bytes()) {
            return Err(Error::drm_protected("EPUB is protected by DRM (idpf)"));
        }
        let result = EpubFormatPlugin::new().open(source, opts);
        match result {
            Err(e) if self.bug == Bug::DrmIgnored && e.kind == ErrorKind::DrmProtected => {
                Err(Error::new(ErrorKind::InvalidDocument, format!("epub: {e}")))
            }
            Err(e) => Err(e),
            Ok(backend) if self.bug.wraps_backend() => Ok(Box::new(FaultBackend {
                inner: backend,
                bug: self.bug,
            }) as Box<dyn Backend>),
            Ok(backend) => Ok(backend),
        }
    }
}

fn glyph_text_spans(glyphs: &[RawGlyph]) -> (String, Vec<(usize, usize, usize)>) {
    let mut flat = String::new();
    let mut spans = Vec::with_capacity(glyphs.len());
    for (index, glyph) in glyphs.iter().enumerate() {
        let start = flat.len();
        flat.push_str(&glyph.text);
        spans.push((index, start, flat.len()));
    }
    (flat, spans)
}

fn find_word_span(flat: &str, prefix: &str) -> Option<(usize, usize)> {
    let bytes = flat.as_bytes();
    let p = prefix.as_bytes();
    if p.is_empty() || bytes.len() < p.len() {
        return None;
    }
    let mut i = 0;
    while i + p.len() <= bytes.len() {
        if &bytes[i..i + p.len()] == p {
            let mut j = i + p.len();
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j > i + p.len() {
                return Some((i, j));
            }
        }
        i += 1;
    }
    None
}

fn drop_marker_word(glyphs: &mut Vec<RawGlyph>) {
    let (flat, spans) = glyph_text_spans(glyphs);
    if let Some((start, end)) = find_word_span(&flat, "tok") {
        let mut drop = vec![false; glyphs.len()];
        for &(index, a, b) in &spans {
            if a < end && b > start {
                drop[index] = true;
            }
        }
        let mut flags = drop.into_iter();
        glyphs.retain(|_| !flags.next().unwrap_or(false));
        return;
    }
    let mut removed = false;
    glyphs.retain(|g| {
        let hit = g.text.chars().any(|c| c == 't');
        if hit {
            removed = true;
        }
        !hit
    });
    if !removed && !glyphs.is_empty() {
        glyphs.remove(0);
    }
}

fn shift_marker_past_page(glyphs: &mut [RawGlyph]) {
    let (flat, spans) = glyph_text_spans(glyphs);
    if let Some((start, end)) = find_word_span(&flat, "tab") {
        let mut mark = vec![false; glyphs.len()];
        for &(index, a, b) in &spans {
            if a < end && b > start {
                mark[index] = true;
            }
        }
        for (index, glyph) in glyphs.iter_mut().enumerate() {
            if mark[index] {
                for point in glyph.quad.points.iter_mut() {
                    point.x += 100_000.0;
                }
            }
        }
        return;
    }
    if let Some(glyph) = glyphs.last_mut() {
        for point in glyph.quad.points.iter_mut() {
            point.x += 100_000.0;
        }
    }
}

struct FaultBackend {
    inner: Box<dyn Backend>,
    bug: Bug,
}

impl FaultBackend {
    fn mutate(&self, mut content: PageContent) -> PageContent {
        match self.bug {
            Bug::DropWord => drop_marker_word(&mut content.glyphs),
            Bug::TableClip => shift_marker_past_page(&mut content.glyphs),
            _ => {}
        }
        content
    }
}

impl Backend for FaultBackend {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn format(&self) -> FormatId {
        self.inner.format()
    }
    fn capabilities(&self) -> FormatCapabilities {
        self.inner.capabilities()
    }
    fn format_version(&self) -> Option<String> {
        self.inner.format_version()
    }
    fn reflow_options(&self) -> Option<&ReflowOptions> {
        self.inner.reflow_options()
    }
    fn reflow(
        &self,
        opts: &ReflowOptions,
        cancel: &CancelToken,
    ) -> Option<reader_core::Result<Box<dyn Backend>>> {
        self.inner.reflow(opts, cancel).map(|r| {
            r.map(|inner| {
                Box::new(FaultBackend {
                    inner,
                    bug: self.bug,
                }) as Box<dyn Backend>
            })
        })
    }
    fn pagination_state(&self) -> PaginationState {
        self.inner.pagination_state()
    }
    fn settle_pagination(
        &self,
        cancel: &CancelToken,
    ) -> Option<reader_core::Result<Box<dyn Backend>>> {
        self.inner.settle_pagination(cancel).map(|r| {
            r.map(|inner| {
                Box::new(FaultBackend {
                    inner,
                    bug: self.bug,
                }) as Box<dyn Backend>
            })
        })
    }
    fn anchor_at(&self, page: usize, top: Option<f32>) -> DocLocation {
        self.inner.anchor_at(page, top)
    }
    fn locate(&self, loc: &DocLocation) -> Option<(usize, Option<f32>)> {
        let out = self.inner.locate(loc);
        if self.bug == Bug::AnchorDrift
            && let Some((page, top)) = out
        {
            let count = self.inner.page_count();
            if count > 1 {
                let mut bad = (page + (count / 2).max(1)) % count;
                if bad == page {
                    bad = (page + 1) % count;
                }
                return Some((bad, top));
            }
        }
        out
    }
    fn note_preview(&self, page: usize, link_index: usize) -> Option<reader_core::NotePreview> {
        if self.bug == Bug::NotePreviewDropped {
            return None;
        }
        self.inner.note_preview(page, link_index)
    }
    fn text_source(&self) -> TextSource {
        self.inner.text_source()
    }
    fn page_count(&self) -> usize {
        self.inner.page_count()
    }
    fn page_size(&self, page: usize) -> reader_core::Result<Size> {
        self.inner.page_size(page)
    }
    fn info(&self) -> DocInfo {
        self.inner.info()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        self.inner.outline()
    }
    fn links(&self, page: usize) -> Vec<PageLink> {
        self.inner.links(page)
    }
    fn content(&self, page: usize) -> reader_core::Result<PageContent> {
        let content = self.inner.content(page)?;
        Ok(self.mutate(content))
    }
    fn content_styled(&self, page: usize) -> reader_core::Result<PageContent> {
        let content = self.inner.content_styled(page)?;
        Ok(self.mutate(content))
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self.inner.rasterizer()
    }
    fn bytes(&self) -> Option<&[u8]> {
        self.inner.bytes()
    }
    fn display_list(
        &self,
        page: usize,
        scale: f32,
        opts: reader_core::display::ListOptions,
    ) -> Option<reader_core::display::PageList> {
        self.inner.display_list(page, scale, opts)
    }
}

fn effective_theme(theme: PageTheme, bug: Bug) -> PageTheme {
    if bug == Bug::ThemeKeepImagesIgnored && theme.is_dark() && theme.keep_images() {
        theme.with_keep_images(false)
    } else {
        theme
    }
}

fn gpu_theme(theme: PageTheme, bug: Bug) -> PageTheme {
    if bug == Bug::GpuThemeMismatch {
        PageTheme::Original
    } else {
        effective_theme(theme, bug)
    }
}

fn render_cpu(
    doc: &Document,
    page: usize,
    scale: f32,
    theme: PageTheme,
    bug: Bug,
    region: Option<PixelRect>,
    cancel: &CancelToken,
) -> Result<Bitmap, String> {
    let req = RenderRequest {
        theme: effective_theme(theme, bug),
        region,
        ..RenderRequest::page(page, scale)
    };
    doc.render_complete(&req, cancel).map_err(|e| e.to_string())
}

fn convert_to_pdf_host(
    doc: &Document,
    opts: &ConvertOptions,
    cancel: &CancelToken,
    bug: Bug,
) -> Result<Vec<u8>, String> {
    if bug == Bug::ConvertLosesText {
        let mut o = opts.clone();
        o.text_layer = false;
        return to_pdf(doc, &o, cancel).map_err(|e| e.to_string());
    }
    to_pdf(doc, opts, cancel).map_err(|e| e.to_string())
}

fn pixel_at(data: &[u8], width: u32, height: u32, px: i64, py: i64) -> [u8; 4] {
    let x = px.clamp(0, i64::from(width) - 1) as u32;
    let y = py.clamp(0, i64::from(height) - 1) as u32;
    let i = (y * width + x) as usize * 4;
    [data[i], data[i + 1], data[i + 2], data[i + 3]]
}

fn point_at(data: &[u8], width: u32, height: u32, pt: (f32, f32), scale: f32) -> [u8; 4] {
    let x = (f64::from(pt.0) * f64::from(scale)).floor() as i64;
    let y = (f64::from(pt.1) * f64::from(scale)).floor() as i64;
    pixel_at(data, width, height, x, y)
}

fn near(got: [u8; 4], want: [u8; 4], tol: i32) -> bool {
    (0..4).all(|i| (i32::from(got[i]) - i32::from(want[i])).abs() <= tol)
}

fn require_near(got: [u8; 4], want: [u8; 4], tol: i32, what: &str) -> Result<(), String> {
    if !near(got, want, tol) {
        return Err(format!(
            "{what}: pixel {got:?} is not within {tol} of {want:?}"
        ));
    }
    Ok(())
}

// ---- GPU renderer (same path as the desktop views use) ------------------------------------

struct PageGpu {
    gpu: reader_render_gpu::Gpu,
    renderer: reader_render_gpu::Renderer,
}

fn page_gpu() -> Result<Option<&'static Mutex<PageGpu>>, String> {
    static GPU: OnceLock<Result<Mutex<PageGpu>, String>> = OnceLock::new();
    if !crate::ink_materials::gpu_requested() {
        return Ok(None);
    }
    GPU.get_or_init(|| PageGpu::new().map(Mutex::new))
        .as_ref()
        .map(Some)
        .map_err(Clone::clone)
}

impl PageGpu {
    fn new() -> Result<Self, String> {
        use reader_render_gpu::wgpu;
        reader_desktop::rune::gpu::register_wgsl_compiler();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = crate::ink_materials::poll_once(
            instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
        )
        .ok_or("GPU adapter request didn't finish")?
        .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = crate::ink_materials::poll_once(
            adapter.request_device(&wgpu::DeviceDescriptor::default()),
        )
        .ok_or("GPU device request didn't finish")?
        .map_err(|e| format!("no GPU device: {e}"))?;
        let renderer = reader_render_gpu::Renderer::new(&device).map_err(|e| e.to_string())?;
        Ok(Self {
            gpu: reader_render_gpu::Gpu {
                device,
                queue,
                adapter: adapter.get_info().name,
            },
            renderer,
        })
    }

    fn draw(
        &mut self,
        doc: &Document,
        page: usize,
        scale: f32,
        theme: PageTheme,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        use reader_core::display::vello_cpu::{kurbo::Affine, peniko::Color};
        use reader_render_gpu::{PageScene, Placement, wgpu};
        let list_opts = reader_core::display::ListOptions {
            theme,
            ..Default::default()
        };
        if doc.display_list(page, scale, list_opts).is_none() {
            return Err(format!("page {page} has no display list for GPU rendering"));
        }
        let scene =
            PageScene::build_with(doc, page, scale, list_opts).map_err(|e| e.to_string())?;
        let size = doc.page_size(page).map_err(|e| e.to_string())?;
        let (width, height) = RenderRequest::full_pixels(size, scale);
        let device = &self.gpu.device;
        let target = reader_render_gpu::target_texture(device, width, height);
        let view = target.create_view(&Default::default());
        let [r, g, b, a] = theme.paper();
        let placement = Placement {
            scene: &scene,
            transform: Affine::scale(f64::from(scale)),
            clip: None,
        };
        self.renderer
            .render_complete(
                &self.gpu,
                &view,
                width,
                height,
                Color::from_rgba8(r, g, b, a),
                &[placement],
            )
            .map_err(|e| e.to_string())?;
        let row = (width * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        self.gpu.queue.submit([encoder.finish()]);
        let (tx, rx) = channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        Ok((
            mapped
                .chunks(row as usize)
                .flat_map(|r| &r[..(width * 4) as usize])
                .copied()
                .collect(),
            width,
            height,
        ))
    }
}

// ---- Randomised in-memory EPUB fixtures ----------------------------------------------------

#[derive(Clone, Debug)]
struct TocNode {
    title: String,
    marker: Option<String>,
    children: Vec<TocNode>,
}

struct MainFixture {
    bytes: Vec<u8>,
    title: String,
    author: String,
    subject: String,
    description: String,
    language: String,
    publisher: String,
    external_uri: String,
    markers: Vec<String>,
    heading_markers: Vec<String>,
    table_markers: Vec<String>,
    note1_phrase: String,
    note2_phrase: String,
    image_marker: String,
    svg_marker: String,
    rtl_marker: String,
    doc_link_target_marker: String,
    outline: Vec<TocNode>,
}

struct Alloc {
    next: u32,
    all: Vec<String>,
}

impl Alloc {
    fn tok(&mut self) -> String {
        self.next += 1;
        let marker = format!("tok{:03}", self.next);
        self.all.push(marker.clone());
        marker
    }
}

const BOOK_CSS: &str = r#"
@font-face { font-family: "PlainFace"; src: url("../fonts/plain.ttf"); }
@font-face { font-family: "WoffFace"; src: url("../fonts/woff.woff"); }
@font-face { font-family: "IdpfFace"; src: url("../fonts/idpf.ttf"); }
@font-face { font-family: "LegacyFace"; src: url("../fonts/legacy.ttf"); }
.f-plain { font-family: "PlainFace"; }
.f-woff { font-family: "WoffFace"; }
.f-idpf { font-family: "IdpfFace"; }
.f-legacy { font-family: "LegacyFace"; }
body { line-height: 1.4; }
h1 { font-size: 1.6em; }
h2 { font-size: 1.3em; }
h3 { font-size: 1.1em; }
blockquote { margin-left: 14pt; }
table { border-collapse: collapse; width: 100%; }
td, th { border: 1px solid #333333; padding: 2pt; }
pre { white-space: pre-wrap; font-family: monospace; }
"#;

fn build_main(seed: u64) -> MainFixture {
    let mut alloc = Alloc {
        next: 0,
        all: Vec::new(),
    };
    let mut heading_markers = Vec::new();
    let mut table_markers = Vec::new();
    let title = format!("EPUB Suite {:04x}", seed & 0xFFFF);
    let author = format!("Author {:03x}", (seed >> 12) & 0xFFF);
    let subject = format!("subject-{:04x}", seed & 0xFFFF);
    let description = format!("Description for seed {:04x}", seed & 0xFFFF);
    let language = "en".to_string();
    let publisher = "Tear Press".to_string();
    let identifier = uuid_from_seed(seed);
    let external_uri = format!("https://example.org/epub/{:04x}", seed & 0xFFFF);

    // Chapter one: headings, inline formatting, quote, lists, code, diagram, table, notes, links.
    let h1 = alloc.tok();
    heading_markers.push(h1.clone());
    let intro = alloc.tok();
    let h2 = alloc.tok();
    heading_markers.push(h2.clone());
    let anchor_tok = alloc.tok();
    let h3 = alloc.tok();
    heading_markers.push(h3.clone());
    let fmt = alloc.tok();
    let bq = alloc.tok();
    let li1 = alloc.tok();
    let li2 = alloc.tok();
    let li3 = alloc.tok();
    let pre = alloc.tok();
    let svg = alloc.tok();
    let tab1 = "tab001".to_string();
    let tab2 = "tab002".to_string();
    let tab3 = "tab003".to_string();
    let tab4 = "tab004".to_string();
    for t in [&tab1, &tab2, &tab3, &tab4] {
        alloc.all.push(t.clone());
        table_markers.push(t.clone());
    }
    let note_ref = alloc.tok();
    let note1 = alloc.tok();
    let note2 = alloc.tok();
    let ext = alloc.tok();

    let mut c1 = String::new();
    c1.push_str(&format!("<h1>{h1} Chapter One</h1>"));
    c1.push_str(&format!("<p>{intro} {} </p>", filler(seed, 1, 35)));
    c1.push_str(&format!("<h2 id=\"sec1\">Section 1.1 {h2}</h2>"));
    c1.push_str(&format!(
        "<p>Link target {anchor_tok} {} </p>",
        filler(seed, 2, 25)
    ));
    c1.push_str(&format!("<h3>Subsection {h3}</h3>"));
    c1.push_str(&format!(
        "<p><strong>bold</strong> <em>italic</em> <u>underline</u> H<sub>2</sub>O x<sup>2</sup> <code>code</code> {fmt} {} </p>",
        filler(seed, 3, 20)
    ));
    c1.push_str(&format!(
        "<blockquote><p>Quoted {bq} {} </p></blockquote>",
        filler(seed, 4, 20)
    ));
    c1.push_str(&format!(
        "<ul><li>outer {li1}<ol><li>inner {li2}</li><li>inner two {li3}</li></ol></li></ul>"
    ));
    c1.push_str(&format!("<pre>{pre}\n{}</pre>", "x".repeat(120)));
    c1.push_str("<hr/>");
    c1.push_str(&format!(
        "<div><p>Diagram {svg}</p><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 120 60\" width=\"120\" height=\"60\"><rect x=\"2\" y=\"2\" width=\"40\" height=\"20\" fill=\"#3366cc\"/><circle cx=\"80\" cy=\"20\" r=\"12\" fill=\"#cc3333\"/><path d=\"M10 50 L100 45\" stroke=\"#222222\" stroke-width=\"2\"/></svg></div>"
    ));
    c1.push_str(&format!(
        "<table><thead><tr><th>A</th><th>B</th><th>C</th></tr></thead><tbody><tr><td>{tab1}</td><td colspan=\"2\">{tab2} {}</td></tr><tr><td rowspan=\"2\">{tab3}</td><td>{tab4}</td><td>{}</td></tr><tr><td>cell</td><td>cell</td></tr></tbody></table>",
        filler(seed, 5, 4),
        "W".repeat(40)
    ));
    c1.push_str(&format!(
        "<p>Notes {note_ref}<sup><a id=\"ref1\" href=\"#fn1\" epub:type=\"noteref\" role=\"doc-noteref\">1</a></sup><sup><a id=\"ref2\" href=\"#fn2\">2</a></sup> <a href=\"#sec1\" role=\"doc-link\">doc link</a></p>"
    ));
    c1.push_str(&format!(
        "<p><a href=\"{external_uri}\">external</a> {ext} {} </p>",
        filler(seed, 6, 15)
    ));
    c1.push_str(&format!(
        "<p>{}</p><aside id=\"fn1\" epub:type=\"footnote\"><p>Footnote one note001 {note1}</p></aside><aside id=\"fn2\" epub:type=\"footnote\"><p>Footnote two note002 {note2}</p></aside>",
        filler(seed, 7, 20)
    ));
    let c1_xhtml = xhtml_doc(
        "Chapter One",
        "",
        "<link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/>",
        &c1,
    );

    // Chapter two: colour PNG photograph, GIF, headings and prose.
    let h1_2 = alloc.tok();
    heading_markers.push(h1_2.clone());
    let img = alloc.tok();
    let gif = alloc.tok();
    let h2_2 = alloc.tok();
    heading_markers.push(h2_2.clone());
    let p2a = alloc.tok();
    let p2b = alloc.tok();
    let p2c = alloc.tok();
    let mut c2 = String::new();
    c2.push_str(&format!("<h1>{h1_2} Chapter Two</h1>"));
    c2.push_str(&format!("<p>{p2a} {} </p>", filler(seed, 8, 35)));
    c2.push_str(&format!(
        "<p><img src=\"images/photo.png\" alt=\"photograph\" width=\"96\" height=\"64\"/> Photo {img}</p>"
    ));
    c2.push_str(&format!(
        "<p><img src=\"images/pixel.gif\" alt=\"pixel\" width=\"16\" height=\"16\"/> Gif {gif}</p>"
    ));
    c2.push_str(&format!("<h2 id=\"sec2\">Section Two {h2_2}</h2>"));
    c2.push_str(&format!("<p>{p2b} {} </p>", filler(seed, 9, 40)));
    c2.push_str(&format!("<p>{p2c} {} </p>", filler(seed, 10, 40)));
    let c2_xhtml = xhtml_doc(
        "Chapter Two",
        "",
        "<link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/>",
        &c2,
    );

    // Chapter three: malformed markup, entities, duplicate attributes, a script and unclosed tags.
    let h1_3 = alloc.tok();
    heading_markers.push(h1_3.clone());
    let h2_3 = alloc.tok();
    heading_markers.push(h2_3.clone());
    let m1 = alloc.tok();
    let m2 = alloc.tok();
    let m3 = alloc.tok();
    let m4 = alloc.tok();
    let m5 = alloc.tok();
    let m6 = alloc.tok();
    let m7 = alloc.tok();
    let c3_xhtml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html [ <!ENTITY xxe \"do-not-resolve\"> ]>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><head><title>Chapter Three</title><link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/></head><body><h1 id=\"ch3\">Chapter Three {h1_3}</h1><h2 id=\"sec3\">Section Three {h2_3}</h2><p>Entities &nbsp; &mdash; &rsquo; and bare & amp {m1}<br>line after br {m2}<p>unclosed paragraph {m3}<ul><li>first item {m4}<li>second item {m5}</ul><div id=\"dup\" class=\"a\" class=\"b\">duplicate attrs {m6}</div><script>window.bad = \"scripted tok999\";</script><p>after script {m7}</p></body></html>"
    );

    // Chapter four: RTL with mixed Arabic, Hebrew and ASCII digits.
    let rtl_h1 = alloc.tok();
    let rtl_marker = alloc.tok();
    let rtl_prose = alloc.tok();
    let rtl_body = format!(
        "<h1 dir=\"rtl\">RTL {rtl_h1}</h1><p dir=\"rtl\">مرحبا بالعالم שלום עולם 2026 {rtl_marker}</p><p dir=\"rtl\">{rtl_prose} {} </p>",
        filler(seed, 11, 16)
    );
    let rtl_xhtml = xhtml_doc(
        "RTL",
        " dir=\"rtl\" lang=\"ar\"",
        "<link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/>",
        &rtl_body,
    );

    // Chapter five: embedded synthetic fonts in plain, WOFF1 and both obfuscations.
    let fh = alloc.tok();
    heading_markers.push(fh.clone());
    let f_plain = alloc.tok();
    let f_woff = alloc.tok();
    let f_idpf = alloc.tok();
    let f_legacy = alloc.tok();
    let fonts_body = format!(
        "<h1>Fonts {fh}</h1><p class=\"f-plain\">Plain {f_plain}</p><p class=\"f-woff\">Woff {f_woff}</p><p class=\"f-idpf\">Idpf {f_idpf}</p><p class=\"f-legacy\">Legacy {f_legacy}</p>"
    );
    let fonts_xhtml = xhtml_doc(
        "Fonts",
        "",
        "<link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/>",
        &fonts_body,
    );

    // Cover page with an inline SVG raster-image reference.
    let cover_xhtml = xhtml_doc(
        "Cover",
        "",
        "",
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 120 160\" width=\"120\" height=\"160\"><image xlink:href=\"images/cover.png\" width=\"120\" height=\"160\"/></svg>",
    );

    let outline = vec![
        TocNode {
            title: "Part One".into(),
            marker: None,
            children: vec![
                TocNode {
                    title: "Chapter One".into(),
                    marker: Some(h1.clone()),
                    children: Vec::new(),
                },
                TocNode {
                    title: "Chapter Two".into(),
                    marker: Some(h1_2.clone()),
                    children: Vec::new(),
                },
            ],
        },
        TocNode {
            title: "Chapter Three".into(),
            marker: Some(h1_3.clone()),
            children: vec![TocNode {
                title: "Section Three".into(),
                marker: Some(h2_3.clone()),
                children: Vec::new(),
            }],
        },
        TocNode {
            title: "RTL Chapter".into(),
            marker: Some(rtl_marker.clone()),
            children: Vec::new(),
        },
        TocNode {
            title: "Fonts".into(),
            marker: Some(fh.clone()),
            children: Vec::new(),
        },
    ];

    let nav_body = "<nav epub:type=\"toc\" id=\"toc\"><h1>Contents</h1><ol><li><span>Part One</span><ol><li><a href=\"ch1.xhtml\">Chapter One</a></li><li><a href=\"ch2.xhtml\">Chapter Two</a></li></ol></li><li><a href=\"ch3.xhtml\">Chapter Three</a><ol><li><a href=\"ch3.xhtml#sec3\">Section Three</a></li></ol></li><li><a href=\"rtl.xhtml\">RTL Chapter</a></li><li><a href=\"fonts.xhtml\">Fonts</a></li></ol></nav>";
    let nav_xhtml = xhtml_doc("Contents", "", "", nav_body);
    let ncx = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\"><head><meta name=\"dtb:uid\" content=\"{identifier}\"/></head><docTitle><text>{title}</text></docTitle><navMap><navPoint id=\"np1\" playOrder=\"1\"><navLabel><text>Part One</text></navLabel><content src=\"ch1.xhtml\"/><navPoint id=\"np2\" playOrder=\"2\"><navLabel><text>Chapter One</text></navLabel><content src=\"ch1.xhtml\"/></navPoint><navPoint id=\"np3\" playOrder=\"3\"><navLabel><text>Chapter Two</text></navLabel><content src=\"ch2.xhtml\"/></navPoint></navPoint><navPoint id=\"np4\" playOrder=\"4\"><navLabel><text>Chapter Three</text></navLabel><content src=\"ch3.xhtml\"/><navPoint id=\"np5\" playOrder=\"5\"><navLabel><text>Section Three</text></navLabel><content src=\"ch3.xhtml#sec3\"/></navPoint></navPoint><navPoint id=\"np6\" playOrder=\"6\"><navLabel><text>RTL Chapter</text></navLabel><content src=\"rtl.xhtml\"/></navPoint><navPoint id=\"np7\" playOrder=\"7\"><navLabel><text>Fonts</text></navLabel><content src=\"fonts.xhtml\"/></navPoint></navMap></ncx>"
    );
    let encryption = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.idpf.org/2008/embedding\"/><enc:CipherData><enc:CipherReference URI=\"fonts/idpf.ttf\"/></enc:CipherData></enc:EncryptedData><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://ns.adobe.com/pdf/enc#RC\"/><enc:CipherData><enc:CipherReference URI=\"fonts/legacy.ttf\"/></enc:CipherData></enc:EncryptedData></encryption>";

    let manifest = "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/><item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/><item id=\"css\" href=\"styles/book.css\" media-type=\"text/css\"/><item id=\"coverimg\" href=\"images/cover.png\" media-type=\"image/png\" properties=\"cover-image\"/><item id=\"photo\" href=\"images/photo.png\" media-type=\"image/png\"/><item id=\"gif\" href=\"images/pixel.gif\" media-type=\"image/gif\"/><item id=\"fplain\" href=\"fonts/plain.ttf\" media-type=\"font/ttf\"/><item id=\"fwoff\" href=\"fonts/woff.woff\" media-type=\"font/woff\"/><item id=\"fidpf\" href=\"fonts/idpf.ttf\" media-type=\"font/ttf\"/><item id=\"flegacy\" href=\"fonts/legacy.ttf\" media-type=\"font/ttf\"/><item id=\"cover\" href=\"cover.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"ch1\" href=\"ch1.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"ch2\" href=\"ch2.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"ch3\" href=\"ch3.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"rtl\" href=\"rtl.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"fonts\" href=\"fonts.xhtml\" media-type=\"application/xhtml+xml\"/>";
    let spine = "<itemref idref=\"cover\"/><itemref idref=\"ch1\"/><itemref idref=\"ch2\"/><itemref idref=\"ch3\"/><itemref idref=\"rtl\"/><itemref idref=\"fonts\"/>";
    let metadata = format!(
        "<dc:identifier id=\"pub-id\">{identifier}</dc:identifier><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator><dc:subject>{subject}</dc:subject><dc:description>{description}</dc:description><dc:language>{language}</dc:language><dc:publisher>{publisher}</dc:publisher><dc:date>2024-01-02</dc:date><meta property=\"dcterms:modified\">2024-01-02T03:04:05Z</meta>"
    );
    let opf = opf_doc("3.0", &metadata, manifest, " toc=\"ncx\"", spine);

    let plain_font = synthetic_font().to_vec();
    let woff_font = woff1_from_ttf(&plain_font);
    let idpf_font = idpf_obfuscate(&plain_font, &identifier);
    let legacy_font = legacy_uuid_obfuscate(&plain_font, &identifier);
    let bytes = zip_book(vec![
        ("OEBPS/content.opf".to_string(), opf.into_bytes()),
        ("OEBPS/nav.xhtml".to_string(), nav_xhtml.into_bytes()),
        ("OEBPS/toc.ncx".to_string(), ncx.into_bytes()),
        (
            "OEBPS/styles/book.css".to_string(),
            BOOK_CSS.as_bytes().to_vec(),
        ),
        ("OEBPS/images/photo.png".to_string(), gradient_png(seed)),
        ("OEBPS/images/cover.png".to_string(), cover_png(seed)),
        ("OEBPS/images/pixel.gif".to_string(), gif_2x2()),
        ("OEBPS/fonts/plain.ttf".to_string(), plain_font),
        ("OEBPS/fonts/woff.woff".to_string(), woff_font),
        ("OEBPS/fonts/idpf.ttf".to_string(), idpf_font),
        ("OEBPS/fonts/legacy.ttf".to_string(), legacy_font),
        ("OEBPS/cover.xhtml".to_string(), cover_xhtml.into_bytes()),
        ("OEBPS/ch1.xhtml".to_string(), c1_xhtml.into_bytes()),
        ("OEBPS/ch2.xhtml".to_string(), c2_xhtml.into_bytes()),
        ("OEBPS/ch3.xhtml".to_string(), c3_xhtml.into_bytes()),
        ("OEBPS/rtl.xhtml".to_string(), rtl_xhtml.into_bytes()),
        ("OEBPS/fonts.xhtml".to_string(), fonts_xhtml.into_bytes()),
        (
            "META-INF/encryption.xml".to_string(),
            encryption.as_bytes().to_vec(),
        ),
    ]);

    MainFixture {
        bytes,
        title,
        author,
        subject,
        description,
        language,
        publisher,
        external_uri,
        markers: alloc.all,
        heading_markers,
        table_markers,
        note1_phrase: "note001".to_string(),
        note2_phrase: "note002".to_string(),
        image_marker: img,
        svg_marker: svg,
        rtl_marker,
        doc_link_target_marker: h2,
        outline,
    }
}

struct Epub2Fixture {
    bytes: Vec<u8>,
    markers: Vec<String>,
    outline: Vec<TocNode>,
}

fn build_epub2(seed: u64) -> Epub2Fixture {
    let title = format!("EPUB2 Suite {:04x}", seed & 0xFFFF);
    let identifier = uuid_from_seed(seed ^ 0x5555);
    let m1 = "e201".to_string();
    let m2 = "e202".to_string();
    let body = format!(
        "<h1>EPUB2 Chapter {m1}</h1><h2 id=\"sec\">Section {m2}</h2><p>{} </p>",
        filler(seed, 20, 30)
    );
    let chapter = xhtml_doc("EPUB2 Chapter", "", "", &body);
    let ncx = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\"><head><meta name=\"dtb:uid\" content=\"{identifier}\"/></head><docTitle><text>{title}</text></docTitle><navMap><navPoint id=\"n1\" playOrder=\"1\"><navLabel><text>Part One</text></navLabel><content src=\"chapter.xhtml\"/><navPoint id=\"n2\" playOrder=\"2\"><navLabel><text>Chapter One</text></navLabel><content src=\"chapter.xhtml#sec\"/></navPoint></navPoint></navMap></ncx>"
    );
    let metadata = format!(
        "<dc:identifier id=\"pub-id\">{identifier}</dc:identifier><dc:title>{title}</dc:title><dc:creator>EPUB2 Author</dc:creator><dc:language>en</dc:language>"
    );
    let manifest = "<item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/><item id=\"ch\" href=\"chapter.xhtml\" media-type=\"application/xhtml+xml\"/>";
    let opf = opf_doc(
        "2.0",
        &metadata,
        manifest,
        " toc=\"ncx\"",
        "<itemref idref=\"ch\"/>",
    );
    let bytes = zip_book(vec![
        ("OEBPS/content.opf".to_string(), opf.into_bytes()),
        ("OEBPS/toc.ncx".to_string(), ncx.into_bytes()),
        ("OEBPS/chapter.xhtml".to_string(), chapter.into_bytes()),
    ]);
    Epub2Fixture {
        bytes,
        markers: vec![m1.clone(), m2.clone()],
        outline: vec![TocNode {
            title: "Part One".into(),
            marker: Some(m1),
            children: vec![TocNode {
                title: "Chapter One".into(),
                marker: Some(m2),
                children: Vec::new(),
            }],
        }],
    }
}

const FXL_STYLE: &str = "body { margin: 0; background-image: url(\"images/photo.png\"); background-size: cover; } .abs { position: absolute; left: 40px; top: 60px; width: 520px; }";

fn build_fxl(seed: u64) -> (Vec<u8>, Vec<String>) {
    let m1 = "fxl001".to_string();
    let m2 = "fxl002".to_string();
    let body = format!("<div class=\"abs\"><h1>Fixed {m1}</h1><p>Fixed layout text {m2}</p></div>");
    let chapter = xhtml_doc(
        "Fixed",
        "",
        &format!(
            "<meta name=\"viewport\" content=\"width=600, height=800\"/><style>{}</style>",
            FXL_STYLE
        ),
        &body,
    );
    let metadata = format!(
        "<dc:identifier id=\"pub-id\">{}</dc:identifier><dc:title>Fixed Layout</dc:title><dc:language>en</dc:language><meta property=\"rendition:layout\">pre-paginated</meta>",
        uuid_from_seed(seed ^ 0x7777)
    );
    let manifest = "<item id=\"ch\" href=\"ch.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"photo\" href=\"images/photo.png\" media-type=\"image/png\"/>";
    let opf = opf_doc(
        "3.0",
        &metadata,
        manifest,
        " page-progression-direction=\"rtl\"",
        "<itemref idref=\"ch\"/>",
    );
    let bytes = zip_book(vec![
        ("OEBPS/content.opf".to_string(), opf.into_bytes()),
        ("OEBPS/ch.xhtml".to_string(), chapter.into_bytes()),
        (
            "OEBPS/images/photo.png".to_string(),
            gradient_png(seed ^ 0x9999),
        ),
    ]);
    (bytes, vec![m1, m2])
}

struct LargeFixture {
    bytes: Vec<u8>,
    markers: Vec<String>,
    chapters: usize,
}

fn build_large(seed: u64) -> LargeFixture {
    let chapters = 10usize;
    let mut markers = Vec::new();
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut nav_items = String::new();
    let mut files: Vec<(String, Vec<u8>, bool)> = Vec::new();
    for chapter in 0..chapters {
        let marker = format!("ltok{:03}", chapter + 1);
        markers.push(marker.clone());
        manifest.push_str(&format!("<item id=\"c{chapter}\" href=\"c{chapter}.xhtml\" media-type=\"application/xhtml+xml\"/>"));
        spine.push_str(&format!("<itemref idref=\"c{chapter}\"/>"));
        nav_items.push_str(&format!(
            "<li><a href=\"c{chapter}.xhtml\">Large Chapter {}</a></li>",
            chapter + 1
        ));
        let mut body = format!("<h1>Large Chapter {} {marker}</h1>", chapter + 1);
        // Enough spine text to exceed the lazy-layout threshold (128 KiB of
        // uncompressed spine content), not just the archive padding file.
        for p in 0..64usize {
            body.push_str(&format!(
                "<p>{} </p>",
                filler(seed, 100 + chapter as u64 * 100 + p as u64, 35)
            ));
        }
        let chapter_xhtml = xhtml_doc(&format!("Large Chapter {}", chapter + 1), "", "", &body);
        files.push((
            format!("OEBPS/c{chapter}.xhtml"),
            chapter_xhtml.into_bytes(),
            false,
        ));
    }
    let mut padding = Vec::with_capacity(140 * 1024);
    let mut z = mix64(seed ^ 0xABCD_EF01);
    while padding.len() < 140 * 1024 {
        z = mix64(z.wrapping_add(0x9E37_79B9_7F4A_7C15));
        padding.extend_from_slice(&z.to_le_bytes());
    }
    files.push(("OEBPS/media/padding.bin".to_string(), padding, false));
    let nav = xhtml_doc(
        "Large",
        "",
        "",
        &format!("<nav epub:type=\"toc\"><ol>{nav_items}</ol></nav>"),
    );
    let metadata = format!(
        "<dc:identifier id=\"pub-id\">{}</dc:identifier><dc:title>Large Book</dc:title><dc:language>en</dc:language>",
        uuid_from_seed(seed ^ 0x2222)
    );
    let opf = opf_doc(
        "3.0",
        &metadata,
        &format!(
            "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>{manifest}<item id=\"pad\" href=\"media/padding.bin\" media-type=\"application/octet-stream\"/>"
        ),
        "",
        &spine,
    );
    files.push(("OEBPS/content.opf".to_string(), opf.into_bytes(), true));
    files.push(("OEBPS/nav.xhtml".to_string(), nav.into_bytes(), true));
    let bytes = zip_book_modes(files);
    LargeFixture {
        bytes,
        markers,
        chapters,
    }
}

// ---- Minimal archives for DRM, corrupt and bounded inputs ----------------------------------

fn single_chapter_epub(
    body: &str,
    extra_files: Vec<(String, Vec<u8>)>,
    meta_extra: &str,
    spine_attrs: &str,
    deflate_chapter: bool,
) -> Vec<u8> {
    let chapter = xhtml_doc("Single", "", "", body);
    let metadata = format!(
        "<dc:identifier id=\"pub-id\">urn:uuid:12345678-1234-5678-1234-567812345678</dc:identifier><dc:title>Single</dc:title><dc:language>en</dc:language>{meta_extra}"
    );
    let manifest = "<item id=\"ch\" href=\"ch.xhtml\" media-type=\"application/xhtml+xml\"/>";
    let opf = opf_doc(
        "3.0",
        &metadata,
        manifest,
        spine_attrs,
        "<itemref idref=\"ch\"/>",
    );
    let mut files = vec![
        ("OEBPS/content.opf".to_string(), opf.into_bytes(), true),
        (
            "OEBPS/ch.xhtml".to_string(),
            chapter.into_bytes(),
            deflate_chapter,
        ),
    ];
    for (name, data) in extra_files {
        files.push((name, data, true));
    }
    zip_book_modes(files)
}

fn drm_fixtures() -> (Vec<(String, Vec<u8>)>, Vec<u8>, Vec<String>) {
    let chapter_body = "<h1>DRM</h1><p>drm001</p>";
    let enc_aes = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#aes128-cbc\"/><enc:CipherData><enc:CipherReference URI=\"ch.xhtml\"/></enc:CipherData></enc:EncryptedData></encryption>";
    let rights_aes = "<rights xmlns=\"http://ns.adobe.com/adept\"><encryptedKey>QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFB</encryptedKey></rights>";
    let aes = single_chapter_epub(
        chapter_body,
        vec![
            (
                "META-INF/encryption.xml".into(),
                enc_aes.as_bytes().to_vec(),
            ),
            ("META-INF/rights.xml".into(), rights_aes.as_bytes().to_vec()),
        ],
        "",
        "",
        true,
    );
    let enc_lcp = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.w3.org/2009/xmlenc11#aes256-cbc\"/><ds:RetrievalMethod xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\" Type=\"http://readium.org/2014/01/lcp#EncryptedContentKey\"/><enc:CipherData><enc:CipherReference URI=\"ch.xhtml\"/></enc:CipherData></enc:EncryptedData></encryption>";
    let lcp = single_chapter_epub(
        chapter_body,
        vec![
            (
                "META-INF/encryption.xml".into(),
                enc_lcp.as_bytes().to_vec(),
            ),
            (
                "META-INF/license.lcpl".into(),
                b"{\"id\":\"test\"}".to_vec(),
            ),
        ],
        "",
        "",
        true,
    );
    let enc_sinf = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"urn:example:sinf\"/><enc:CipherData><enc:CipherReference URI=\"ch.xhtml\"/></enc:CipherData></enc:EncryptedData></encryption>";
    let sinf = single_chapter_epub(
        chapter_body,
        vec![
            (
                "META-INF/encryption.xml".into(),
                enc_sinf.as_bytes().to_vec(),
            ),
            (
                "META-INF/sinf.xml".into(),
                b"<sinf xmlns=\"urn:example\"><sData/></sinf>".to_vec(),
            ),
        ],
        "",
        "",
        true,
    );
    let weak_rights = "<rights xmlns=\"urn:example\"><kdrm>plain</kdrm></rights>";
    let weak = single_chapter_epub(
        "<h1>Weak</h1><p>weak001</p>",
        vec![(
            "META-INF/rights.xml".into(),
            weak_rights.as_bytes().to_vec(),
        )],
        "",
        "",
        true,
    );
    (
        vec![
            ("aes".to_string(), aes),
            ("lcp".to_string(), lcp),
            ("sinf".to_string(), sinf),
        ],
        weak,
        vec!["weak001".to_string()],
    )
}

fn security_fixtures() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let traversal = single_chapter_epub(
        "<h1>Traversal</h1><p>trav001</p>",
        vec![(
            "../evil.xhtml".into(),
            b"<html><body>evil</body></html>".to_vec(),
        )],
        "",
        "",
        true,
    );
    let ratio_body = format!("<h1>Ratio</h1><p>{}</p>", "a".repeat(380_000));
    let bomb_ratio = single_chapter_epub(&ratio_body, Vec::new(), "", "", true);
    let mut many = Vec::new();
    for i in 0..270u32 {
        many.push((format!("META-INF/pad{i:03}.txt"), b"x".to_vec()));
    }
    let bomb_entries = single_chapter_epub("<h1>Entries</h1><p>entries001</p>", many, "", "", true);
    let corrupt_garbage = b"not a zip archive at all".to_vec();
    let mut corrupt_zip = b"PK\x03\x04".to_vec();
    corrupt_zip.extend_from_slice(&[0xAA; 64]);
    (
        traversal,
        bomb_ratio,
        bomb_entries,
        corrupt_garbage,
        corrupt_zip,
    )
}

// ---- Shared checks -------------------------------------------------------------------------

fn marker_page(doc: &Document, marker: &str) -> Result<usize, String> {
    for page in 0..doc.page_count() {
        let tp = doc.text_page(page).map_err(|e| e.to_string())?;
        if tp.text().contains(marker) {
            return Ok(page);
        }
    }
    Err(format!("marker {marker:?} not found in any page"))
}

fn all_text(doc: &Document) -> Result<String, String> {
    let mut out = String::new();
    for page in 0..doc.page_count() {
        let tp = doc
            .text_page(page)
            .map_err(|e| format!("text page {page}: {e}"))?;
        out.push_str(&tp.text());
        out.push('\n');
    }
    Ok(out)
}

fn verify_markers(doc: &Document, markers: &[String], label: &str) -> Result<String, String> {
    let text = all_text(doc)?;
    // Emergency overflow breaking wraps a too-wide token between two lines (never
    // dropping any character); join wrapped lines when checking that a marker is
    // still present in the text layer.
    let joined: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    for marker in markers {
        if !joined.contains(marker.as_str()) {
            return Err(format!("{label}: dropped marker word {marker:?}"));
        }
    }
    Ok(text)
}

fn check_outline(
    doc: &Document,
    got: &[OutlineItem],
    want: &[TocNode],
    label: &str,
) -> Result<(), String> {
    if got.len() != want.len() {
        return Err(format!(
            "{label}: outline length {} != {}",
            got.len(),
            want.len()
        ));
    }
    for (g, w) in got.iter().zip(want) {
        if g.title != w.title {
            return Err(format!(
                "{label}: outline title {:?} != {:?}",
                g.title, w.title
            ));
        }
        if let Some(marker) = &w.marker {
            let page = g
                .page
                .ok_or_else(|| format!("{label}: outline {:?} has no page", w.title))?;
            if page >= doc.page_count() {
                return Err(format!(
                    "{label}: outline {:?} page {page} out of range",
                    w.title
                ));
            }
            let tp = doc.text_page(page).map_err(|e| e.to_string())?;
            if !tp.text().contains(marker.as_str()) {
                return Err(format!(
                    "{label}: outline {:?} page {page} lacks marker {marker:?}",
                    w.title
                ));
            }
        } else if let Some(page) = g.page
            && page >= doc.page_count()
        {
            return Err(format!(
                "{label}: outline {:?} page {page} out of range",
                w.title
            ));
        }
        check_outline(doc, &g.children, &w.children, label)?;
    }
    Ok(())
}

fn check_geometry(doc: &Document, label: &str) -> Result<(), String> {
    for page in 0..doc.page_count() {
        let size = doc.page_size(page).map_err(|e| e.to_string())?;
        let (_, content) = doc.styled_page(page).map_err(|e| e.to_string())?;
        for glyph in &content.glyphs {
            for point in glyph.quad.points {
                if !point.x.is_finite() || !point.y.is_finite() {
                    return Err(format!("{label}: non-finite glyph point on page {page}"));
                }
            }
            let b = glyph.quad.bbox();
            if !b.x0.is_finite() || !b.y0.is_finite() || !b.x1.is_finite() || !b.y1.is_finite() {
                return Err(format!("{label}: non-finite glyph bbox on page {page}"));
            }
            if b.x0 < -1.0 || b.y0 < -1.0 || b.x1 > size.w + 1.0 || b.y1 > size.h + 1.0 {
                return Err(format!(
                    "{label}: glyph out of bounds on page {page}: {b:?} page {}x{}",
                    size.w, size.h
                ));
            }
        }
        for quad in &content.images {
            let b = quad.bbox();
            if !b.x0.is_finite() || !b.y0.is_finite() || !b.x1.is_finite() || !b.y1.is_finite() {
                return Err(format!("{label}: non-finite image bbox on page {page}"));
            }
            if b.x0 < -1.0 || b.y0 < -1.0 || b.x1 > size.w + 1.0 || b.y1 > size.h + 1.0 {
                return Err(format!(
                    "{label}: image out of bounds on page {page}: {b:?}"
                ));
            }
        }
    }
    Ok(())
}

fn spread(rgb: [u8; 4]) -> i32 {
    let hi = i32::from(rgb[0])
        .max(i32::from(rgb[1]))
        .max(i32::from(rgb[2]));
    let lo = i32::from(rgb[0])
        .min(i32::from(rgb[1]))
        .min(i32::from(rgb[2]));
    hi - lo
}

fn find_color_point(
    doc: &Document,
    bmp: &Bitmap,
    page: usize,
    scale: f32,
) -> Result<(f32, f32), String> {
    let (_, content) = doc.styled_page(page).map_err(|e| e.to_string())?;
    let mut best: Option<(i32, (f32, f32))> = None;
    for quad in &content.images {
        let b = quad.bbox();
        if b.width() < 1.0 || b.height() < 1.0 {
            continue;
        }
        for (fx, fy) in [
            (0.5f32, 0.5f32),
            (0.25, 0.25),
            (0.75, 0.75),
            (0.5, 0.25),
            (0.25, 0.5),
        ] {
            let pt = (b.x0 + b.width() * fx, b.y0 + b.height() * fy);
            let px = point_at(&bmp.data, bmp.width, bmp.height, pt, scale);
            let s = spread(px);
            if best.is_none_or(|(bs, _)| s > bs) {
                best = Some((s, pt));
            }
        }
    }
    if let Some((s, pt)) = best
        && s >= 20
    {
        return Ok(pt);
    }
    let mut fallback: Option<(i32, (f32, f32))> = None;
    for y in 0..bmp.height {
        for x in 0..bmp.width {
            let px = pixel_at(&bmp.data, bmp.width, bmp.height, i64::from(x), i64::from(y));
            let s = spread(px);
            if fallback.is_none_or(|(bs, _)| s > bs) {
                fallback = Some((s, (((x as f32) + 0.5) / scale, ((y as f32) + 0.5) / scale)));
            }
        }
    }
    match fallback {
        Some((s, pt)) if s >= 20 => Ok(pt),
        Some((s, _)) => Err(format!(
            "page {page} has no colour image (max channel spread {s})"
        )),
        None => Err(format!("page {page} render is empty")),
    }
}

fn max_bitmap_spread(bmp: &Bitmap) -> i32 {
    let mut best = 0;
    for px in bmp.data.chunks_exact(4) {
        let s = spread([px[0], px[1], px[2], px[3]]);
        if s > best {
            best = s;
        }
    }
    best
}

// ---- Worker owning the prebuilt in-memory fixtures -----------------------------------------

struct Worker {
    seed: u64,
    bug: Bug,
    registry: FormatRegistry,
    main: MainFixture,
    epub2: Epub2Fixture,
    fxl_bytes: Vec<u8>,
    fxl_markers: Vec<String>,
    large: LargeFixture,
    drm_cases: Vec<(String, Vec<u8>)>,
    weak_kdrm: Vec<u8>,
    weak_markers: Vec<String>,
    traversal: Vec<u8>,
    bomb_ratio: Vec<u8>,
    bomb_entries: Vec<u8>,
    corrupt_garbage: Vec<u8>,
    corrupt_zip: Vec<u8>,
}

impl Worker {
    fn new(seed: u64, bug: Bug) -> Result<Self, String> {
        let main = build_main(seed);
        let epub2 = build_epub2(seed);
        let (fxl_bytes, fxl_markers) = build_fxl(seed);
        let large = build_large(seed);
        if large.bytes.len() <= 128 * 1024 {
            return Err(format!(
                "large fixture is {} bytes, under 128 KiB",
                large.bytes.len()
            ));
        }
        let (drm_cases, weak_kdrm, weak_markers) = drm_fixtures();
        let (traversal, bomb_ratio, bomb_entries, corrupt_garbage, corrupt_zip) =
            security_fixtures();
        let registry = FormatRegistry::with_builtins();
        registry.register(Box::new(FaultPlugin { bug }));
        Ok(Self {
            seed,
            bug,
            registry,
            main,
            epub2,
            fxl_bytes,
            fxl_markers,
            large,
            drm_cases,
            weak_kdrm,
            weak_markers,
            traversal,
            bomb_ratio,
            bomb_entries,
            corrupt_garbage,
            corrupt_zip,
        })
    }

    fn open(&self, bytes: Vec<u8>, name: &str, opts: &OpenOptions) -> Result<Document, Error> {
        Document::from_bytes_with(bytes, Some(name), &self.registry, opts)
    }

    fn open_plain(&self, bytes: Vec<u8>, name: &str) -> Result<Document, Error> {
        self.open(bytes, name, &OpenOptions::default())
    }

    fn apply(&self, action: Action) -> Result<(), String> {
        match action {
            Action::OpenCore => self.open_core(),
            Action::Reflow { variant } => self.reflow_action(variant),
            Action::SearchSelect => self.search_select(),
            Action::RenderTheme { theme, scale } => self.render_theme(theme, scale),
            Action::GpuParity => self.gpu_parity(),
            Action::NotesOutlineLinks => self.notes_outline_links(),
            Action::ConvertRoundTrip => self.convert_round_trip(),
            Action::SecurityDrm => self.security_drm(),
            Action::DisabledFormat => self.disabled_format(),
            Action::SecurityBounds => self.security_bounds(),
            Action::BoxMargins { variant } => self.box_margins(variant),
        }
    }

    fn open_core(&self) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("open main EPUB: {e}"))?;
        if doc.format() != FormatId::Epub {
            return Err(format!("format {:?} != Epub", doc.format()));
        }
        if doc.is_pdf() {
            return Err("EPUB document reported as PDF".into());
        }
        if doc.is_editable() {
            return Err("EPUB document reported editable".into());
        }
        let caps = doc.capabilities();
        if !caps.is_reflowable() || caps.is_fixed_page() {
            return Err(format!("reflowable EPUB capabilities wrong: {caps:?}"));
        }
        if caps.is_editable()
            || !caps.can_convert_to_pdf()
            || !caps.contains(FormatCapabilities::TEXT)
        {
            return Err(format!("EPUB capabilities incomplete: {caps:?}"));
        }
        if doc.text_source() != TextSource::Document {
            return Err(format!("text source {:?} != Document", doc.text_source()));
        }
        if doc.page_count() == 0 {
            return Err("EPUB opened with zero pages".into());
        }
        if !doc
            .format_version()
            .as_deref()
            .is_some_and(|v| v.starts_with('3'))
        {
            return Err(format!(
                "EPUB version {:?} is not EPUB 3",
                doc.format_version()
            ));
        }
        let info = doc.info();
        if info.title.as_deref() != Some(self.main.title.as_str()) {
            return Err(format!("title {:?} != {:?}", info.title, self.main.title));
        }
        if info.author.as_deref() != Some(self.main.author.as_str()) {
            return Err(format!(
                "author {:?} != {:?}",
                info.author, self.main.author
            ));
        }
        if info.subject.as_deref() != Some(self.main.description.as_str()) {
            return Err(format!(
                "subject {:?} != {:?}",
                info.subject, self.main.description
            ));
        }
        if info.keywords.as_deref() != Some(self.main.subject.as_str()) {
            return Err(format!(
                "keywords {:?} != {:?}",
                info.keywords, self.main.subject
            ));
        }
        if info.creator.as_deref() != Some(self.main.publisher.as_str()) {
            return Err(format!(
                "creator {:?} != {:?}",
                info.creator, self.main.publisher
            ));
        }
        if info.lang.as_deref() != Some(self.main.language.as_str()) {
            return Err(format!("lang {:?} != {:?}", info.lang, self.main.language));
        }
        if info.creation_date.as_deref() != Some("2024-01-02")
            || info.modification_date.as_deref() != Some("2024-01-02T03:04:05Z")
        {
            return Err(format!(
                "dates {:?} / {:?} wrong",
                info.creation_date, info.modification_date
            ));
        }
        let text = verify_markers(&doc, &self.main.markers, "open")?;
        if text.contains("tok999") || text.contains("scripted") {
            return Err("script content leaked into extracted text".into());
        }
        let _ = marker_page(&doc, &self.main.svg_marker)?;
        let mut path_pages = 0usize;
        for page in 0..doc.page_count() {
            let analysis = doc.analyze(page).map_err(|e| e.to_string())?;
            if analysis.paths > 0 {
                path_pages += 1;
            }
        }
        if path_pages == 0 {
            return Err("inline SVG diagram drew no vector paths".into());
        }
        let reg = FormatRegistry::with_builtins();
        let (meta, enabled) = reg
            .find_by_extension("epub")
            .ok_or("registry has no epub extension")?;
        if meta.id != FormatId::Epub || !enabled {
            return Err(format!(
                "epub extension belongs to {:?} enabled {enabled}",
                meta.id
            ));
        }
        if !reg.has_extension("EPUB", true) {
            return Err("registry has_extension EPUB failed".into());
        }
        let (mime_meta, mime_enabled) = reg
            .find_by_mime("application/epub+zip; charset=utf-8")
            .ok_or("registry has no epub MIME type")?;
        if mime_meta.id != FormatId::Epub || !mime_enabled {
            return Err(format!(
                "epub MIME belongs to {:?} enabled {mime_enabled}",
                mime_meta.id
            ));
        }
        if !reg
            .enabled_extensions()
            .iter()
            .any(|e| e.eq_ignore_ascii_case("epub"))
        {
            return Err("enabled_extensions lacks epub".into());
        }
        if !reg
            .enabled_mime_types()
            .iter()
            .any(|m| *m == "application/epub+zip")
        {
            return Err("enabled_mime_types lacks application/epub+zip".into());
        }
        if !reg
            .enabled_ut_types()
            .iter()
            .any(|u| *u == "org.idpf.epub-container")
        {
            return Err("enabled_ut_types lacks org.idpf.epub-container".into());
        }
        if !reg.accepts_path(Path::new("novel.epub"), true)
            || !reg.accepts_path(Path::new("doc.PDF"), true)
        {
            return Err("accepts_path rejected a known document".into());
        }
        if reg.accepts_path(Path::new("notes.txt"), true) {
            return Err("accepts_path accepted notes.txt".into());
        }
        if reg.display_name(FormatId::Epub) != "EPUB" {
            return Err(format!(
                "display_name {:?}",
                reg.display_name(FormatId::Epub)
            ));
        }
        Ok(())
    }

    fn reflow_options(&self, variant: u8) -> ReflowOptions {
        let h = mix64(self.seed ^ (u64::from(variant) + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let font_size_pt = 9.0 + (h % 16) as f32;
        let fonts = [
            ReflowFont::Publisher,
            ReflowFont::Serif,
            ReflowFont::Sans,
            ReflowFont::Mono,
        ];
        let font = fonts[((h >> 8) % 4) as usize].clone();
        let line_heights = [1.25f32, 1.45, 1.7];
        let line_height = line_heights[((h >> 12) % 3) as usize];
        let margins = [(22.0f32, 22.0f32), (48.0, 42.0), (72.0, 64.0)];
        let (mg_h, mg_v) = margins[((h >> 16) % 3) as usize];
        let aligns = [
            ReflowAlign::Publisher,
            ReflowAlign::Start,
            ReflowAlign::Justify,
        ];
        let align = aligns[((h >> 20) % 3) as usize];
        let sizes = [(420.0f32, 595.0f32), (360.0, 560.0), (480.0, 700.0)];
        let (page_width_pt, page_height_pt) = sizes[((h >> 24) % 3) as usize];
        ReflowOptions {
            page_width_pt,
            page_height_pt,
            font,
            font_size_pt,
            line_height,
            margin_horizontal_pt: mg_h,
            margin_vertical_pt: mg_v,
            align,
            hyphenate: (h >> 30) & 1 == 1,
            publisher_styles: (h >> 31) & 1 == 1,
            pagination: PaginationMode::Paginated,
            eager: true,
        }
    }

    fn reflow_action(&self, variant: u8) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("reflow open: {e}"))?;
        let cancel = CancelToken::new();
        let opts = self.reflow_options(variant);
        let new_doc = doc
            .reflow(&opts, &cancel)
            .map_err(|e| format!("reflow: {e}"))?;
        if new_doc.id() == doc.id() {
            return Err("reflow reused document id".into());
        }
        if new_doc.format() != FormatId::Epub || !new_doc.capabilities().is_reflowable() {
            return Err(format!(
                "reflow format/caps wrong: {:?} {:?}",
                new_doc.format(),
                new_doc.capabilities()
            ));
        }
        if new_doc.reflow_options() != Some(&opts) {
            return Err("reflow options were not recorded".into());
        }
        let first = new_doc.page_size(0).map_err(|e| e.to_string())?;
        if (first.w - opts.page_width_pt).abs() > 0.01
            || (first.h - opts.page_height_pt).abs() > 0.01
        {
            return Err(format!(
                "reflow page size {}x{} != {}x{}",
                first.w, first.h, opts.page_width_pt, opts.page_height_pt
            ));
        }
        if new_doc.page_count() < 2 {
            return Err(format!(
                "reflow produced only {} pages",
                new_doc.page_count()
            ));
        }
        let _ = verify_markers(&new_doc, &self.main.markers, "reflow")?;
        check_geometry(&new_doc, "reflow")?;

        for marker in &self.main.table_markers {
            let mut found = false;
            for page in 0..new_doc.page_count() {
                let tp = new_doc.text_page(page).map_err(|e| e.to_string())?;
                let size = new_doc.page_size(page).map_err(|e| e.to_string())?;
                for word in &tp.words {
                    if tp.text_range(word.chars.clone()).trim() == marker.as_str() {
                        let b = word.bbox;
                        if !b.x0.is_finite()
                            || !b.y0.is_finite()
                            || !b.x1.is_finite()
                            || !b.y1.is_finite()
                        {
                            return Err(format!("table marker {marker:?} has non-finite box"));
                        }
                        if b.x0 < -0.5 || b.x1 > size.w - 0.5 || b.y0 < -0.5 || b.y1 > size.h + 0.5
                        {
                            return Err(format!(
                                "table marker {marker:?} clipped on page {page}: {b:?} in {}x{}",
                                size.w, size.h
                            ));
                        }
                        found = true;
                        break;
                    }
                }
                if found {
                    break;
                }
            }
            if !found {
                return Err(format!("table marker {marker:?} missing from reflow"));
            }
        }

        for marker in &self.main.heading_markers {
            let mut found = false;
            for page in 0..new_doc.page_count() {
                let tp = new_doc.text_page(page).map_err(|e| e.to_string())?;
                for word in &tp.words {
                    if tp.text_range(word.chars.clone()).trim() == marker.as_str() {
                        let line = tp
                            .line_of(word.chars.start)
                            .ok_or_else(|| format!("heading {marker:?} has no line"))?;
                        if line + 1 >= tp.lines.len() {
                            return Err(format!(
                                "orphaned heading {marker:?} at the bottom of page {page}"
                            ));
                        }
                        found = true;
                        break;
                    }
                }
                if found {
                    break;
                }
            }
            if !found {
                return Err(format!("heading marker {marker:?} missing from reflow"));
            }
        }

        let mut text_pages = Vec::new();
        for page in 0..new_doc.page_count() {
            let tp = new_doc.text_page(page).map_err(|e| e.to_string())?;
            if !tp.lines.is_empty() {
                text_pages.push(page);
            }
        }
        if text_pages.is_empty() {
            return Err("reflow produced no text pages".into());
        }
        let picks = [0usize, text_pages.len() / 2, text_pages.len() - 1];
        for pick in picks {
            let page = text_pages[pick];
            let tp = new_doc.text_page(page).map_err(|e| e.to_string())?;
            let line = &tp.lines[tp.lines.len() / 2];
            let top = Some((line.bbox.y0 + line.bbox.y1) * 0.5);
            let anchor = new_doc.anchor_at(page, top);
            match anchor {
                DocLocation::Flow { spine, block, .. } => {
                    let (page2, top2) = new_doc.locate(&anchor).ok_or_else(|| {
                        format!("reflow lost anchor from page {page}: {anchor:?}")
                    })?;
                    if page2 >= new_doc.page_count() {
                        return Err(format!("anchor located to out-of-range page {page2}"));
                    }
                    if let Some(t) = top2
                        && (!t.is_finite() || t < 0.0)
                    {
                        return Err(format!("anchor located to invalid top {t}"));
                    }
                    match new_doc.anchor_at(page2, top2) {
                        DocLocation::Flow {
                            spine: s2,
                            block: b2,
                            ..
                        } if s2 == spine && b2 == block => {}
                        other => {
                            return Err(format!(
                                "anchor drift: page {page} spine {spine} block {block} located to page {page2} then {other:?}"
                            ));
                        }
                    }
                }
                other => {
                    return Err(format!(
                        "anchor_at returned {other:?} on reflowable document"
                    ));
                }
            }
        }
        Ok(())
    }

    fn search_select(&self) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("search open: {e}"))?;
        let _ = verify_markers(&doc, &self.main.markers, "search")?;
        let cancel = CancelToken::new();
        for k in 0..4u64 {
            let index = (mix64(self.seed ^ k.wrapping_mul(0x9E37_79B9_7F4A_7C15)) as usize)
                % self.main.markers.len();
            let marker = &self.main.markers[index];
            let mut hits = Vec::new();
            doc.search(
                marker,
                SearchOptions::default(),
                0..doc.page_count(),
                &cancel,
                |page, found| {
                    for hit in found {
                        hits.push((page, hit));
                    }
                    true
                },
            )
            .map_err(|e| format!("search {marker}: {e}"))?;
            if hits.is_empty() {
                return Err(format!("search for marker {marker:?} found no hits"));
            }
            for (page, hit) in hits.iter().take(3) {
                if hit.rects.is_empty() {
                    return Err(format!(
                        "search hit {marker:?} on page {page} has no rectangles"
                    ));
                }
                let tp = doc.text_page(*page).map_err(|e| e.to_string())?;
                let size = doc.page_size(*page).map_err(|e| e.to_string())?;
                if hit.start >= hit.end || hit.end > tp.chars.len() {
                    return Err(format!(
                        "search hit range {}..{} invalid for {} chars",
                        hit.start,
                        hit.end,
                        tp.chars.len()
                    ));
                }
                for r in &hit.rects {
                    if !r.x0.is_finite()
                        || !r.y0.is_finite()
                        || !r.x1.is_finite()
                        || !r.y1.is_finite()
                    {
                        return Err(format!("search hit {marker:?} has non-finite rect"));
                    }
                    if r.x0 < -1.0
                        || r.y0 < -1.0
                        || r.x1 > size.w + 1.0
                        || r.y1 > size.h + 1.0
                        || r.x1 <= r.x0
                        || r.y1 <= r.y0
                    {
                        return Err(format!("search hit {marker:?} rect out of page: {r:?}"));
                    }
                }
                let mut sel = Selection::start(&tp, hit.start, Granularity::Char);
                sel.extend(&tp, hit.end);
                let text = doc.selection_text(&sel).map_err(|e| e.to_string())?;
                if text != *marker {
                    return Err(format!("selection of hit {marker:?} copied {text:?}"));
                }
            }
        }
        Ok(())
    }

    fn render_theme(&self, theme_spec: ThemeSpec, scale_idx: u8) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("render open: {e}"))?;
        let cancel = CancelToken::new();
        let scale = SCALES[usize::from(scale_idx.min(2))];
        let theme = theme_spec.theme();
        let page = marker_page(&doc, &self.main.heading_markers[0])?;
        let size = doc.page_size(page).map_err(|e| e.to_string())?;
        let bmp = render_cpu(&doc, page, scale, theme, self.bug, None, &cancel)?;
        let (ew, eh) = RenderRequest::full_pixels(size, scale);
        if (bmp.width, bmp.height) != (ew, eh) {
            return Err(format!(
                "theme {theme_spec:?}: bitmap {}x{} != {ew}x{eh}",
                bmp.width, bmp.height
            ));
        }
        let paper = point_at(&bmp.data, bmp.width, bmp.height, (2.0, 2.0), scale);
        require_near(
            paper,
            theme.paper(),
            1,
            &format!("theme {theme_spec:?} paper"),
        )?;
        let rx = (bmp.width / 5).min(bmp.width - 1);
        let ry = (bmp.height / 5).min(bmp.height - 1);
        let rw = ((bmp.width * 3) / 5).max(1).min(bmp.width - rx);
        let rh = ((bmp.height * 3) / 5).max(1).min(bmp.height - ry);
        let region = PixelRect::new(rx, ry, rw, rh);
        let tile = render_cpu(&doc, page, scale, theme, self.bug, Some(region), &cancel)?;
        if (tile.width, tile.height) != (rw, rh) {
            return Err(format!(
                "theme {theme_spec:?}: tile dims {}x{} != {rw}x{rh}",
                tile.width, tile.height
            ));
        }
        let mut worst = (0u8, 0u32, 0u32);
        for y in 0..rh {
            for x in 0..rw {
                let a = pixel_at(
                    &bmp.data,
                    bmp.width,
                    bmp.height,
                    i64::from(rx + x),
                    i64::from(ry + y),
                );
                let b = pixel_at(&tile.data, rw, rh, i64::from(x), i64::from(y));
                for ch in 0..4 {
                    let d = a[ch].abs_diff(b[ch]);
                    if d > worst.0 {
                        worst = (d, x, y);
                    }
                }
            }
        }
        if worst.0 > 2 {
            return Err(format!(
                "theme {theme_spec:?}: tiled region differs by {} at ({},{})",
                worst.0, worst.1, worst.2
            ));
        }
        let photo_page = marker_page(&doc, &self.main.image_marker)?;
        let orig_bmp = render_cpu(
            &doc,
            photo_page,
            1.0,
            PageTheme::Original,
            Bug::None,
            None,
            &cancel,
        )?;
        let (_, photo_content) = doc.styled_page(photo_page).map_err(|e| e.to_string())?;
        let mut samples = Vec::new();
        for quad in &photo_content.images {
            let b = quad.bbox();
            if b.width() < 1.0 || b.height() < 1.0 {
                continue;
            }
            for (fx, fy) in [
                (0.5f32, 0.5f32),
                (0.25, 0.25),
                (0.75, 0.75),
                (0.5, 0.25),
                (0.25, 0.5),
                (0.75, 0.5),
                (0.5, 0.75),
                (0.25, 0.75),
                (0.75, 0.25),
            ] {
                samples.push((b.x0 + b.width() * fx, b.y0 + b.height() * fy));
            }
        }
        if samples.is_empty() {
            return Err(format!("theme {theme_spec:?}: photo page has no images"));
        }
        let themed_bmp = render_cpu(&doc, photo_page, 1.0, theme, self.bug, None, &cancel)?;
        let mut worst_ch = 0;
        let mut worst_pair = ([0u8; 4], [0u8; 4]);
        let mut compared = 0usize;
        for pt in samples {
            let orig = point_at(&orig_bmp.data, orig_bmp.width, orig_bmp.height, pt, 1.0);
            // Skip pixels that land on the Original paper (a transparent image pixel or
            // a degenerate quad); changing the paper is not an image colour change.
            if orig[0] >= 250 && orig[1] >= 250 && orig[2] >= 250 {
                continue;
            }
            compared += 1;
            let got = point_at(
                &themed_bmp.data,
                themed_bmp.width,
                themed_bmp.height,
                pt,
                1.0,
            );
            for ch in 0..3 {
                let d = (i32::from(got[ch]) - i32::from(orig[ch])).abs();
                if d > worst_ch {
                    worst_ch = d;
                    worst_pair = (got, orig);
                }
            }
        }
        if compared == 0 {
            return Err(format!(
                "theme {theme_spec:?}: photo samples all landed on paper"
            ));
        }
        if theme.keep_images() {
            if worst_ch > 4 {
                return Err(format!(
                    "theme {theme_spec:?} photo not preserved: {:?} vs {:?}",
                    worst_pair.0, worst_pair.1
                ));
            }
        } else {
            let orig_pt = find_color_point(&doc, &orig_bmp, photo_page, 1.0)
                .unwrap_or((0.0, 0.0));
            let orig = point_at(&orig_bmp.data, orig_bmp.width, orig_bmp.height, orig_pt, 1.0);
            let got = point_at(&themed_bmp.data, themed_bmp.width, themed_bmp.height, orig_pt, 1.0);
            if worst_ch <= 10 {
                return Err(format!(
                    "theme {theme_spec:?} failed to invert photo: {got:?} vs {orig:?}"
                ));
            }
        }
        Ok(())
    }

    fn gpu_parity(&self) -> Result<(), String> {
        let Some(gpu) = page_gpu()? else {
            if self.bug == Bug::GpuThemeMismatch {
                return Err("epub-gpu-theme-mismatch requires READER_TEAR_GPU=1".into());
            }
            return Ok(());
        };
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("gpu open: {e}"))?;
        let cancel = CancelToken::new();
        let themes = theme_specs();
        let theme_spec = themes[1 + (self.seed as usize % (themes.len() - 1))];
        let theme = theme_spec.theme();
        let scale = SCALES[(self.seed as usize / 3) % SCALES.len()];
        let page = marker_page(&doc, &self.main.heading_markers[0])?;
        let cpu = render_cpu(&doc, page, scale, theme, self.bug, None, &cancel)?;
        let (data, gw, gh) = {
            let mut guard = gpu.lock().unwrap_or_else(|e| e.into_inner());
            guard.draw(&doc, page, scale, gpu_theme(theme, self.bug))?
        };
        if (cpu.width, cpu.height) != (gw, gh) {
            return Err(format!(
                "theme {theme_spec:?}: CPU {}x{} vs GPU {gw}x{gh}",
                cpu.width, cpu.height
            ));
        }
        let tp = doc.text_page(page).map_err(|e| e.to_string())?;
        let ch = tp
            .chars
            .iter()
            .find(|c| !c.c.is_whitespace())
            .ok_or("page has no text for GPU parity")?;
        let r = ch.quad.bbox();
        let ink_pt = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
        for (name, pt) in [("paper", (2.0f32, 2.0f32)), ("ink", ink_pt)] {
            let c = point_at(&cpu.data, cpu.width, cpu.height, pt, scale);
            let g = point_at(&data, gw, gh, pt, scale);
            for channel in 0..4 {
                if c[channel].abs_diff(g[channel]) > 3 {
                    return Err(format!(
                        "theme {theme_spec:?} {name}: CPU {c:?} vs GPU {g:?} channel {channel}"
                    ));
                }
            }
        }
        let gpaper = point_at(&data, gw, gh, (2.0, 2.0), scale);
        require_near(
            gpaper,
            theme.paper(),
            3,
            &format!("theme {theme_spec:?} GPU paper"),
        )?;
        Ok(())
    }

    fn notes_outline_links(&self) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("notes open: {e}"))?;
        check_outline(&doc, &doc.outline(), &self.main.outline, "main")?;
        let count = doc.page_count();
        let mut note_seen = [false, false];
        let mut doc_link_found = false;
        let mut doc_link_target_ok = false;
        let mut ext_found = false;
        let mut internal_links = 0usize;
        for page in 0..count {
            let links = doc.links(page);
            for (index, link) in links.iter().enumerate() {
                match &link.target {
                    LinkTarget::Page { page: target, top } => {
                        if *target >= count {
                            return Err(format!(
                                "link on page {page} targets page {target} of {count}"
                            ));
                        }
                        if let Some(t) = top
                            && (!t.is_finite() || *t < 0.0)
                        {
                            return Err(format!("link on page {page} has invalid top {t}"));
                        }
                        internal_links += 1;
                        if let Some(preview) = doc.note_preview(page, index) {
                            let combined = format!(
                                "{} {}",
                                preview.title.as_deref().unwrap_or(""),
                                preview.text
                            );
                            if combined.contains(&self.main.note1_phrase) {
                                note_seen[0] = true;
                            }
                            if combined.contains(&self.main.note2_phrase) {
                                note_seen[1] = true;
                            }
                        } else {
                            doc_link_found = true;
                            let target_page = doc.text_page(*target).map_err(|e| e.to_string())?;
                            if target_page
                                .text()
                                .contains(&self.main.doc_link_target_marker)
                            {
                                doc_link_target_ok = true;
                            }
                        }
                    }
                    LinkTarget::Uri(uri) => {
                        if uri == &self.main.external_uri {
                            ext_found = true;
                        }
                        if doc.note_preview(page, index).is_some() {
                            return Err(format!(
                                "external non-note link ({page}, {index}) returned a note preview"
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        if !note_seen[0] || !note_seen[1] {
            return Err(format!(
                "footnote previews found {note_seen:?} (want both note001 and note002)"
            ));
        }
        if !doc_link_found || !doc_link_target_ok {
            return Err(format!(
                "role=doc-link not linked to target marker (found {doc_link_found}, target {doc_link_target_ok})"
            ));
        }
        if internal_links == 0 {
            return Err("document has no internal page links".into());
        }
        if !ext_found {
            return Err(format!(
                "external URI {:?} missing from links",
                self.main.external_uri
            ));
        }

        let doc2 = self
            .open_plain(self.epub2.bytes.clone(), "epub2.epub")
            .map_err(|e| format!("EPUB2 open: {e}"))?;
        if doc2.format() != FormatId::Epub || !doc2.capabilities().is_reflowable() {
            return Err(format!(
                "EPUB2 format/caps wrong: {:?} {:?}",
                doc2.format(),
                doc2.capabilities()
            ));
        }
        if !doc2
            .format_version()
            .as_deref()
            .is_some_and(|v| v.starts_with('2'))
        {
            return Err(format!("EPUB2 version {:?}", doc2.format_version()));
        }
        let _ = verify_markers(&doc2, &self.epub2.markers, "epub2")?;
        check_outline(&doc2, &doc2.outline(), &self.epub2.outline, "epub2")?;
        Ok(())
    }

    fn convert_round_trip(&self) -> Result<(), String> {
        let doc = self
            .open_plain(self.main.bytes.clone(), "main.epub")
            .map_err(|e| format!("convert open: {e}"))?;
        let cancel = CancelToken::new();
        let opts = ConvertOptions::default();
        let pdf = convert_to_pdf_host(&doc, &opts, &cancel, self.bug)?;
        if !pdf.starts_with(b"%PDF-") {
            return Err("converted bytes lack a PDF header".into());
        }
        let conv = Document::from_bytes(pdf.clone(), None)
            .map_err(|e| format!("reopen converted PDF: {e}"))?;
        if !conv.is_pdf() || !conv.is_editable() {
            return Err("converted document is not an editable PDF".into());
        }
        if !conv.capabilities().contains(FormatCapabilities::TEXT) {
            return Err("converted PDF lacks text capability".into());
        }
        let count = doc.page_count();
        if conv.page_count() != count {
            return Err(format!(
                "converted page count {} != {count}",
                conv.page_count()
            ));
        }
        for page in 0..count {
            let a = doc.page_size(page).map_err(|e| e.to_string())?;
            let b = conv.page_size(page).map_err(|e| e.to_string())?;
            if (a.w - b.w).abs() > 0.01 || (a.h - b.h).abs() > 0.01 {
                return Err(format!(
                    "converted page {page} size {}x{} != {}x{}",
                    b.w, b.h, a.w, a.h
                ));
            }
        }
        let pdf_text = all_text(&conv)?;
        for marker in &self.main.markers {
            if !pdf_text.contains(marker.as_str()) {
                return Err(format!("converted PDF lost marker word {marker:?}"));
            }
        }
        for k in 0..2u64 {
            let index = (mix64(self.seed ^ (k + 77)) as usize) % self.main.markers.len();
            let marker = &self.main.markers[index];
            let mut found = false;
            conv.search(
                marker,
                SearchOptions::default(),
                0..count,
                &cancel,
                |_, hits| {
                    for hit in &hits {
                        if !hit.rects.is_empty() {
                            found = true;
                        }
                    }
                    true
                },
            )
            .map_err(|e| format!("converted search {marker}: {e}"))?;
            if !found {
                return Err(format!("converted PDF marker {marker:?} is not searchable"));
            }
        }
        check_outline(&conv, &conv.outline(), &self.main.outline, "converted")?;
        let mut saw_uri = false;
        let mut saw_page = false;
        for page in 0..count {
            for link in conv.links(page) {
                match link.target {
                    LinkTarget::Uri(uri) => {
                        if uri == self.main.external_uri {
                            saw_uri = true;
                        }
                    }
                    LinkTarget::Page { page: target, .. } => {
                        if target >= count {
                            return Err(format!("converted link targets page {target} of {count}"));
                        }
                        saw_page = true;
                    }
                    _ => {}
                }
            }
        }
        if !saw_uri || !saw_page {
            return Err(format!(
                "converted links not preserved: uri {saw_uri}, page {saw_page}"
            ));
        }
        let image_page = marker_page(&doc, &self.main.image_marker)?;
        let bmp = render_cpu(
            &conv,
            image_page,
            1.0,
            PageTheme::Original,
            Bug::None,
            None,
            &cancel,
        )?;
        let paper = PageTheme::Original.paper();
        let mut nonpaper = 0usize;
        for px in bmp.data.chunks_exact(4) {
            if px[0].abs_diff(paper[0]) > 1
                || px[1].abs_diff(paper[1]) > 1
                || px[2].abs_diff(paper[2]) > 1
            {
                nonpaper += 1;
            }
        }
        let color = max_bitmap_spread(&bmp);
        if nonpaper < 100 || color < 20 {
            return Err(format!(
                "converted PDF image page {image_page} is blank: nonpaper {nonpaper}, colour spread {color}"
            ));
        }
        Ok(())
    }

    fn security_drm(&self) -> Result<(), String> {
        for (name, bytes) in &self.drm_cases {
            match self.open_plain(bytes.clone(), &format!("{name}.epub")) {
                Ok(_) => return Err(format!("DRM fixture {name} opened as plaintext")),
                Err(e) => {
                    if e.kind != ErrorKind::DrmProtected {
                        return Err(format!(
                            "DRM fixture {name} error kind {:?} ({e}), not DrmProtected",
                            e.kind
                        ));
                    }
                    let lower = e.to_string().to_ascii_lowercase();
                    if lower.contains("password-protected") || lower.contains("password protected")
                    {
                        return Err(format!("DRM fixture {name} message is not honest: {e}"));
                    }
                }
            }
        }
        let doc = self
            .open_plain(self.main.bytes.clone(), "obfuscated.epub")
            .map_err(|e| format!("obfuscated-font EPUB rejected: {e}"))?;
        let _ = verify_markers(&doc, &self.main.markers, "obfuscated")?;
        let weak = self
            .open_plain(self.weak_kdrm.clone(), "weak.epub")
            .map_err(|e| format!("weak plaintext rights EPUB rejected: {e}"))?;
        let _ = verify_markers(&weak, &self.weak_markers, "weak")?;
        Ok(())
    }

    fn disabled_format(&self) -> Result<(), String> {
        let reg = FormatRegistry::with_builtins();
        reg.set_enabled(FormatId::Epub, false);
        if reg
            .enabled_extensions()
            .iter()
            .any(|e| e.eq_ignore_ascii_case("epub"))
        {
            return Err("enabled_extensions still lists epub while disabled".into());
        }
        if reg.accepts_path(Path::new("book.epub"), true) {
            return Err("accepts_path accepted epub while disabled".into());
        }
        if self.bug == Bug::DisabledIgnored {
            reg.set_enabled(FormatId::Epub, true);
        }
        match Document::from_bytes_with(
            self.main.bytes.clone(),
            Some("disabled.epub"),
            &reg,
            &OpenOptions::default(),
        ) {
            Ok(_) => return Err("disabled EPUB opened instead of FormatDisabled".into()),
            Err(e) if e.kind == ErrorKind::FormatDisabled => {}
            Err(e) => {
                return Err(format!(
                    "disabled EPUB error kind {:?} ({e}), not FormatDisabled",
                    e.kind
                ));
            }
        }
        reg.set_enabled(FormatId::Epub, true);
        if !reg
            .enabled_extensions()
            .iter()
            .any(|e| e.eq_ignore_ascii_case("epub"))
        {
            return Err("enabled_extensions lacks epub after re-enable".into());
        }
        if !reg.accepts_path(Path::new("book.epub"), true) {
            return Err("accepts_path rejected epub after re-enable".into());
        }
        let doc = Document::from_bytes_with(
            self.main.bytes.clone(),
            Some("enabled.epub"),
            &reg,
            &OpenOptions::default(),
        )
        .map_err(|e| format!("re-enabled EPUB failed to open: {e}"))?;
        let _ = verify_markers(&doc, &self.main.markers, "re-enabled")?;
        Ok(())
    }

    fn box_margins(&self, variant: u8) -> Result<(), String> {
        let h = mix64(
            self.seed ^ (u64::from(variant) + 1).wrapping_mul(0xD6E8_FEB8_6659_FD93),
        );
        let quote_margin_pt = [14.0f32, 18.0, 22.0][(h as usize) % 3];
        let wrap_margin_pt = [16.0f32, 20.0][((h >> 4) as usize) % 2];
        let big_bottom_pt = wrap_margin_pt + 12.0;
        let quote_bottom_pt = if self.bug == Bug::BoxMarginDropped {
            0.0
        } else {
            quote_margin_pt
        };
        let scale = 2.0f32;
        let page_w = 420.0f32;
        let page_h = 595.0f32;
        let mh = 48.0f32;
        let mv = 42.0f32;
        // Percentage margins resolve against the page width (420 * 0.15 = 63pt -> box_x0 = 111pt),
        // while centered 6-char markers sit around x = 188..232pt; probing at 130pt stays inside
        // the bordered/shaded box and clear of the text glyphs.
        let probe_x_pt = mh + page_w * 0.15 + 19.0;

        let css = format!(
            r#"@font-face {{ font-family: "BoxFace"; src: url("fonts/plain.ttf"); }}
body {{ margin: 0; padding: 0; font-family: "BoxFace"; font-size: 12pt; line-height: 1.5; }}
div {{ margin: 0; padding: 0; }}
div.prosequotecol {{
  background-color: #d8d8d8;
  border-top: solid 2pt #101010;
  border-bottom: solid 2pt #101010;
  margin: 12pt 15% 12pt 15%;
  page-break-inside: avoid;
}}
div.prosequotecol p.prosequote {{
  font-size: 12pt;
  line-height: 1.5;
  margin-top: {quote_margin_pt}pt;
  margin-bottom: {quote_bottom_pt}pt;
  margin-left: 12pt;
  margin-right: 12pt;
  text-align: center;
  text-indent: 0;
}}
p.flat {{ margin: 0; text-indent: 0; }}
p.prose {{ margin: 12pt 0; text-indent: 0; }}
p.wrap {{ margin: {wrap_margin_pt}pt 0; text-indent: 0; }}
p.wrapbig {{ margin: {wrap_margin_pt}pt 0 {big_bottom_pt}pt 0; text-indent: 0; }}
p.spacer {{ margin: 0; text-indent: 0; line-height: 1.5; }}
"#
        );
        let ch1 = xhtml_doc(
            "BoxMargins",
            "",
            r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
            r#"<div class="prosequotecol"><p class="prosequote">qtop01</p></div>
<p class="flat">flat01</p>
<p class="prose">mid01</p>
<div class="prosequotecol"><p class="prosequote">qmid02</p></div>
<div><p class="wrap">wrap01</p></div>
<div><p class="wrap">wrap02</p></div>
<div><div><p class="wrapbig">wrap03</p></div></div>
<p class="flat">wrap04</p>"#,
        );
        let mut ch2_body = String::new();
        for i in 0..27 {
            ch2_body.push_str(&format!("<p class=\"spacer\">sp{i:02}</p>"));
        }
        ch2_body.push_str(
            r#"<div class="prosequotecol"><p class="prosequote">qbot03</p></div>"#,
        );
        let ch2 = xhtml_doc(
            "NearBottomBox",
            "",
            r#"<link rel="stylesheet" type="text/css" href="book.css"/>"#,
            &ch2_body,
        );
        let metadata = format!(
            "<dc:identifier id=\"pub-id\">{}</dc:identifier><dc:title>Box Margins</dc:title><dc:language>en</dc:language>",
            uuid_from_seed(self.seed ^ 0x4242 ^ u64::from(variant))
        );
        let manifest = r#"<item id="css" href="book.css" media-type="text/css"/><item id="font" href="fonts/plain.ttf" media-type="font/ttf"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>"#;
        let opf = opf_doc(
            "3.0",
            &metadata,
            manifest,
            "",
            r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#,
        );
        let bytes = zip_book(vec![
            ("OEBPS/content.opf".into(), opf.into_bytes()),
            ("OEBPS/book.css".into(), css.into_bytes()),
            ("OEBPS/fonts/plain.ttf".into(), synthetic_font().to_vec()),
            ("OEBPS/ch1.xhtml".into(), ch1.into_bytes()),
            ("OEBPS/ch2.xhtml".into(), ch2.into_bytes()),
        ]);

        let opts = ReflowOptions {
            page_width_pt: page_w,
            page_height_pt: page_h,
            font: ReflowFont::Publisher,
            font_size_pt: 12.0,
            line_height: 1.5,
            margin_horizontal_pt: mh,
            margin_vertical_pt: mv,
            align: ReflowAlign::Publisher,
            hyphenate: false,
            publisher_styles: true,
            pagination: PaginationMode::Paginated,
            eager: true,
        };
        let doc = self
            .open(
                bytes,
                "box-margins.epub",
                &OpenOptions {
                    reflow: Some(opts),
                    ..Default::default()
                },
            )
            .map_err(|e| format!("open box-margins EPUB: {e}"))?;
        let cancel = CancelToken::new();

        // Scan rendered RGBA pixels along `probe_x_pt` (inside the quote box, clear of
        // the centered text) to locate the top and bottom border rules of each shaded box.
        let scan_boxes = |bmp: &Bitmap| -> Vec<(f32, f32, f32, f32)> {
            let px = (f64::from(probe_x_pt) * f64::from(scale)).round() as i64;
            let mut dark_runs: Vec<(u32, u32)> = Vec::new();
            let mut run_start: Option<u32> = None;
            for y in 0..bmp.height {
                let c = pixel_at(&bmp.data, bmp.width, bmp.height, px, i64::from(y));
                let dark = c[0] < 60 && c[1] < 60 && c[2] < 60;
                match (run_start, dark) {
                    (None, true) => run_start = Some(y),
                    (Some(s), false) => {
                        dark_runs.push((s, y));
                        run_start = None;
                    }
                    _ => {}
                }
            }
            if let Some(s) = run_start {
                dark_runs.push((s, bmp.height));
            }
            let mut boxes = Vec::new();
            let mut i = 0usize;
            while i + 1 < dark_runs.len() {
                let top = dark_runs[i];
                let bot = dark_runs[i + 1];
                if bot.0 > top.1 + 4 {
                    let mid = (top.1 + bot.0) / 2;
                    let mc = pixel_at(&bmp.data, bmp.width, bmp.height, px, i64::from(mid));
                    let shaded = (180..=240).contains(&mc[0])
                        && (180..=240).contains(&mc[1])
                        && (180..=240).contains(&mc[2]);
                    if shaded {
                        boxes.push((
                            top.0 as f32 / scale,
                            top.1 as f32 / scale,
                            bot.0 as f32 / scale,
                            bot.1 as f32 / scale,
                        ));
                        i += 2;
                        continue;
                    }
                }
                i += 1;
            }
            boxes
        };

        let find_word_bbox = |page: usize, marker: &str| -> Result<reader_core::Rect, String> {
            let tp = doc.text_page(page).map_err(|e| e.to_string())?;
            for w in &tp.words {
                if tp.text_range(w.chars.clone()).trim() == marker {
                    return Ok(w.bbox);
                }
            }
            Err(format!("marker {marker:?} not found on page {page}"))
        };

        let check_quote_box = |page: usize,
                               marker: &str,
                               boxes: &[(f32, f32, f32, f32)]|
         -> Result<(f32, f32, f32, f32), String> {
            let wb = find_word_bbox(page, marker)?;
            let Some(&bx) = boxes
                .iter()
                .find(|&&(_, top_y1, bot_y0, _)| top_y1 <= wb.y0 + 0.5 && wb.y1 <= bot_y0 + 0.5)
            else {
                return Err(format!(
                    "{marker} bbox {wb:?} on page {page} not enclosed by any rendered bordered box: {boxes:?}"
                ));
            };
            let gap_above = wb.y0 - bx.1;
            let gap_below = bx.2 - wb.y1;
            if gap_above < quote_margin_pt - 2.5 || gap_below < quote_margin_pt - 2.5 {
                return Err(format!(
                    "{marker} on page {page} lost vertical margin inside bordered box (want ~{quote_margin_pt}pt, got above={gap_above:.2}pt below={gap_below:.2}pt, box={bx:?}, text={wb:?})"
                ));
            }
            if (gap_above - gap_below).abs() > 2.5 {
                return Err(format!(
                    "{marker} on page {page} is not vertically centered between rendered rules (above={gap_above:.2}pt, below={gap_below:.2}pt, diff={:.2}pt)",
                    (gap_above - gap_below).abs()
                ));
            }
            Ok(bx)
        };

        // Page 0: top-of-page quote box, mid-page quote box, and plain wrapper collapse.
        let bmp0 = render_cpu(
            &doc,
            0,
            scale,
            PageTheme::Original,
            Bug::None,
            None,
            &cancel,
        )?;
        let boxes0 = scan_boxes(&bmp0);
        if boxes0.len() != 2 {
            return Err(format!(
                "expected 2 rendered bordered quote boxes on page 0, found {}: {boxes0:?}",
                boxes0.len()
            ));
        }
        let top_box = check_quote_box(0, "qtop01", &boxes0)?;
        let _mid_box = check_quote_box(0, "qmid02", &boxes0)?;

        // Top box starts at the page's top margin (no spurious margin above it).
        if (top_box.0 - mv).abs() > 1.5 {
            return Err(format!(
                "top-of-page quote box started at {:.2}pt, expected {mv}pt",
                top_box.0
            ));
        }
        // `flat01` has margin-top: 0 immediately after `div.prosequotecol` (margin-bottom: 12pt),
        // so `qtop01`'s bottom margin must stay inside the box and not leak into the gap below it.
        let flat1 = find_word_bbox(0, "flat01")?;
        let after_box_gap = flat1.y0 - top_box.3;
        if (after_box_gap - 12.0).abs() > 4.5 {
            return Err(format!(
                "gap below top quote box ({after_box_gap:.2}pt) disagrees with box margin-bottom 12pt (box={top_box:?}, flat01={flat1:?})"
            ));
        }

        // Plain nested wrappers collapse adjacent margins (no doubling) and preserve larger
        // child bottom margins through nested wrappers.
        let w1 = find_word_bbox(0, "wrap01")?;
        let w2 = find_word_bbox(0, "wrap02")?;
        let w3 = find_word_bbox(0, "wrap03")?;
        let w4 = find_word_bbox(0, "wrap04")?;
        let line_h = 18.0f32;
        let step_12 = w2.y0 - w1.y0;
        let step_23 = w3.y0 - w2.y0;
        let step_34 = w4.y0 - w3.y0;
        let want_collapsed = line_h + wrap_margin_pt;
        let want_big = line_h + big_bottom_pt;
        if (step_12 - want_collapsed).abs() > 1.5 || (step_23 - want_collapsed).abs() > 1.5 {
            return Err(format!(
                "plain wrapper margins did not collapse cleanly: step_12={step_12:.2}pt, step_23={step_23:.2}pt, want {want_collapsed:.2}pt"
            ));
        }
        if (step_34 - want_big).abs() > 1.5 {
            return Err(format!(
                "larger child bottom margin dropped through nested plain wrappers: step_34={step_34:.2}pt, want {want_big:.2}pt"
            ));
        }

        // Chapter 2 near-bottom bordered box that breaks onto a fresh page keeps symmetric margins.
        let bot_page = marker_page(&doc, "qbot03")?;
        let bmp_bot = render_cpu(
            &doc,
            bot_page,
            scale,
            PageTheme::Original,
            Bug::None,
            None,
            &cancel,
        )?;
        let boxes_bot = scan_boxes(&bmp_bot);
        let _bot_box = check_quote_box(bot_page, "qbot03", &boxes_bot)?;

        Ok(())
    }

    fn security_bounds(&self) -> Result<(), String> {
        match self.open_plain(self.traversal.clone(), "traversal.epub") {
            Ok(_) => return Err("ZIP path traversal EPUB opened".into()),
            Err(e) => {
                if e.kind != ErrorKind::InvalidDocument
                    || !e.to_string().to_ascii_lowercase().contains("epub")
                {
                    return Err(format!(
                        "traversal error {:?} ({e}) is not InvalidDocument epub",
                        e.kind
                    ));
                }
            }
        }
        for (name, bytes) in [
            ("garbage", self.corrupt_garbage.clone()),
            ("zip", self.corrupt_zip.clone()),
        ] {
            match self.open_plain(bytes, "broken.epub") {
                Ok(_) => return Err(format!("corrupt EPUB {name} opened")),
                Err(e) => {
                    if e.kind != ErrorKind::InvalidDocument {
                        return Err(format!(
                            "corrupt EPUB {name} kind {:?} ({e}), not InvalidDocument",
                            e.kind
                        ));
                    }
                    if e.kind == ErrorKind::InvalidPdf
                        || !e.to_string().to_ascii_lowercase().contains("epub")
                    {
                        return Err(format!("corrupt EPUB {name} reported without epub: {e}"));
                    }
                }
            }
        }
        match open_under_limits(self.bomb_ratio.clone(), EpubLimits::TEST) {
            Err(EpubError::Limit(_)) => {}
            other => return Err(format!("high-ratio ZIP bomb gave {other:?}, not Limit")),
        }
        match open_under_limits(self.bomb_entries.clone(), EpubLimits::TEST) {
            Err(EpubError::Limit(_)) => {}
            other => return Err(format!("entry-count ZIP bomb gave {other:?}, not Limit")),
        }

        let cancel = CancelToken::new();
        let fxl = self
            .open_plain(self.fxl_bytes.clone(), "fixed.epub")
            .map_err(|e| format!("fixed-layout open: {e}"))?;
        if fxl.format() != FormatId::Epub {
            return Err(format!("fixed-layout format {:?}", fxl.format()));
        }
        let fcaps = fxl.capabilities();
        if !fcaps.is_fixed_page() || fcaps.is_reflowable() || fcaps.is_editable() {
            return Err(format!("fixed-layout capabilities wrong: {fcaps:?}"));
        }
        if fxl.info().direction.as_deref() != Some("R2L") {
            return Err(format!(
                "fixed-layout direction {:?} != R2L",
                fxl.info().direction
            ));
        }
        if !fxl
            .format_version()
            .as_deref()
            .is_some_and(|v| v.starts_with('3'))
        {
            return Err(format!("fixed-layout version {:?}", fxl.format_version()));
        }
        if fxl.reflow_options().is_some() {
            return Err("fixed-layout document reported reflow options".into());
        }
        if fxl.page_count() != 1 {
            return Err(format!("fixed-layout page count {} != 1", fxl.page_count()));
        }
        let fsize = fxl.page_size(0).map_err(|e| e.to_string())?;
        if !fsize.w.is_finite() || !fsize.h.is_finite() || fsize.w < 32.0 || fsize.h < 32.0 {
            return Err(format!(
                "fixed-layout page size {}x{} invalid",
                fsize.w, fsize.h
            ));
        }
        if (fsize.w - 450.0).abs() > 0.01 || (fsize.h - 600.0).abs() > 0.01 {
            return Err(format!(
                "fixed-layout page size {}x{} != 450x600 (600x800 CSS px at 0.75 pt/px)",
                fsize.w, fsize.h
            ));
        }
        if !matches!(
            fxl.anchor_at(0, Some(0.0)),
            DocLocation::Page { page: 0, .. }
        ) {
            return Err(format!(
                "fixed-layout anchor_at returned {:?}",
                fxl.anchor_at(0, Some(0.0))
            ));
        }
        match fxl.reflow(&ReflowOptions::default(), &cancel) {
            Err(e) if e.kind == ErrorKind::Unsupported => {}
            other => {
                return Err(format!(
                    "fixed-layout reflow gave {other:?}, not Unsupported"
                ));
            }
        }
        let _ = verify_markers(&fxl, &self.fxl_markers, "fixed-layout")?;
        check_geometry(&fxl, "fixed-layout")?;
        let fbmp = render_cpu(&fxl, 0, 1.0, PageTheme::Original, Bug::None, None, &cancel)?;
        if max_bitmap_spread(&fbmp) < 20 {
            return Err("fixed-layout background image rendered without colour".into());
        }

        let main = self
            .open_plain(self.main.bytes.clone(), "rtl.epub")
            .map_err(|e| format!("RTL open: {e}"))?;
        let rtl_page = marker_page(&main, &self.main.rtl_marker)?;
        let rtl_tp = main.text_page(rtl_page).map_err(|e| e.to_string())?;
        let rtl_text = rtl_tp.text();
        if !rtl_text
            .chars()
            .any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
        {
            return Err(format!(
                "RTL page {rtl_page} lost Hebrew text: {rtl_text:?}"
            ));
        }
        if !rtl_text
            .chars()
            .any(|c| ('\u{0600}'..='\u{06FF}').contains(&c))
        {
            return Err(format!(
                "RTL page {rtl_page} lost Arabic text: {rtl_text:?}"
            ));
        }
        if !rtl_text.contains("2026") {
            return Err(format!(
                "RTL page {rtl_page} lost ASCII digits: {rtl_text:?}"
            ));
        }
        if !rtl_tp.lines.iter().any(|line| line.rtl) {
            return Err(format!("RTL page {rtl_page} has no right-to-left line"));
        }
        let rtl_size = main.page_size(rtl_page).map_err(|e| e.to_string())?;
        let (_, rtl_content) = main.styled_page(rtl_page).map_err(|e| e.to_string())?;
        for glyph in &rtl_content.glyphs {
            let b = glyph.quad.bbox();
            if !b.x0.is_finite()
                || !b.y0.is_finite()
                || b.x0 < -1.0
                || b.y0 < -1.0
                || b.x1 > rtl_size.w + 1.0
                || b.y1 > rtl_size.h + 1.0
            {
                return Err(format!("RTL glyph out of bounds: {b:?}"));
            }
        }

        let opts = ReflowOptions {
            page_width_pt: 420.0,
            page_height_pt: 595.0,
            font_size_pt: 12.0,
            ..ReflowOptions::default()
        };
        let lazy = self
            .open(
                self.large.bytes.clone(),
                "large.epub",
                &OpenOptions {
                    reflow: Some(opts.clone()),
                    ..Default::default()
                },
            )
            .map_err(|e| format!("large lazy open: {e}"))?;
        match lazy.pagination_state() {
            PaginationState::Provisional {
                laid_out,
                total_spine,
            } => {
                if total_spine != self.large.chapters {
                    return Err(format!(
                        "large total_spine {total_spine} != {}",
                        self.large.chapters
                    ));
                }
                if laid_out >= total_spine {
                    return Err(format!(
                        "large Provisional laid_out {laid_out} >= total {total_spine}"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "large lazy pagination state {other:?}, not Provisional"
                ));
            }
        }
        let settled = lazy
            .settle_pagination(&cancel)
            .map_err(|e| format!("settle_pagination: {e}"))?
            .ok_or("settle_pagination returned None")?;
        if settled.pagination_state() != PaginationState::Exact {
            return Err(format!(
                "settled pagination state {:?} != Exact",
                settled.pagination_state()
            ));
        }
        if settled
            .settle_pagination(&cancel)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Err("settle_pagination returned Some on an exact document".into());
        }
        let mut eager_opts = opts.clone();
        eager_opts.eager = true;
        let eager = self
            .open(
                self.large.bytes.clone(),
                "large.epub",
                &OpenOptions {
                    reflow: Some(eager_opts),
                    ..Default::default()
                },
            )
            .map_err(|e| format!("large eager open: {e}"))?;
        if eager.pagination_state() != PaginationState::Exact {
            return Err(format!(
                "eager large pagination state {:?} != Exact",
                eager.pagination_state()
            ));
        }
        if settled.page_count() != eager.page_count() {
            return Err(format!(
                "settled pages {} != eager {}",
                settled.page_count(),
                eager.page_count()
            ));
        }
        let _ = verify_markers(&settled, &self.large.markers, "large")?;
        for page in 0..settled.page_count() {
            let sa = settled.page_size(page).map_err(|e| e.to_string())?;
            let ea = eager.page_size(page).map_err(|e| e.to_string())?;
            if (sa.w - ea.w).abs() > 0.01 || (sa.h - ea.h).abs() > 0.01 {
                return Err(format!(
                    "large page {page} size {}x{} != eager {}x{}",
                    sa.w, sa.h, ea.w, ea.h
                ));
            }
            let st = settled.text_page(page).map_err(|e| e.to_string())?.text();
            let et = eager.text_page(page).map_err(|e| e.to_string())?.text();
            if st != et {
                return Err(format!(
                    "large page {page} text differs between settled and eager"
                ));
            }
        }
        Ok(())
    }
}

// ---- Worker thread running each action -----------------------------------------------------

enum Cmd {
    Run(Action, Sender<Result<(), String>>),
    Quit,
}

struct Runner {
    tx: Sender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Runner {
    fn start(seed: u64, bug: Bug) -> Result<Self, Failure> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let thread = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(seed, bug, rx, ready_tx))
            .map_err(|e| Failure::assert("format-epub/spawn", e.to_string()))?;
        ready_rx
            .recv()
            .map_err(|e| Failure::assert("format-epub/start", e.to_string()))??;
        Ok(Self {
            tx,
            thread: Some(thread),
        })
    }

    fn run(&self, action: Action) -> Result<(), String> {
        let (tx, rx) = channel();
        self.tx
            .send(Cmd::Run(action, tx))
            .map_err(|_| "worker closed".to_string())?;
        rx.recv().map_err(|_| "worker crashed".to_string())?
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn owner(seed: u64, bug: Bug, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    let worker = match Worker::new(seed, bug) {
        Ok(w) => w,
        Err(e) => {
            let _ = ready.send(Err(Failure::assert("format-epub/worker", e)));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(action, reply) => {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.apply(action)))
                        .unwrap_or_else(|p| Err(format!("panic: {}", panic_text(p))));
                let _ = reply.send(result);
            }
            Cmd::Quit => break,
        }
    }
}

// ---- Tear test and host glue ---------------------------------------------------------------

struct Suite;

impl Test for Suite {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "native EPUB 2/3 plugin: adversarial in-memory books, metadata and registry gating, seeded reflow invariants, search and selection, themes and GPU parity, notes/links/outline, PDF conversion, DRM honesty, bounds and lazy pagination".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        if *w.state >= MAX_STEPS {
            return Vec::new();
        }
        let mut out = Vec::new();
        out.push(Choice::exact(Action::OpenCore).weight(3));
        for variant in 0..4u8 {
            out.push(Choice::exact(Action::Reflow { variant }).weight(2));
        }
        out.push(Choice::exact(Action::SearchSelect).weight(2));
        for (index, theme) in theme_specs().into_iter().enumerate() {
            let scale = ((w.seed as usize + index) % SCALES.len()) as u8;
            let weight = match theme {
                ThemeSpec::Night(true) => 6,
                ThemeSpec::Custom { keep: true, .. } => 2,
                _ => 1,
            };
            out.push(Choice::exact(Action::RenderTheme { theme, scale }).weight(weight));
        }
        out.push(Choice::exact(Action::GpuParity).weight(5));
        out.push(Choice::exact(Action::NotesOutlineLinks).weight(4));
        out.push(Choice::exact(Action::ConvertRoundTrip).weight(5));
        out.push(Choice::exact(Action::SecurityDrm).weight(5));
        out.push(Choice::exact(Action::DisabledFormat).weight(5));
        out.push(Choice::exact(Action::SecurityBounds).weight(3));
        for variant in 0..3u8 {
            out.push(Choice::exact(Action::BoxMargins { variant }).weight(4));
        }
        out
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

impl Host for Suite {
    type App = Runner;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let bug = Bug::named(ctx.bug.as_deref());
        Runner::start(ctx.seed, bug)
    }

    fn act(&self, app: &mut Runner, action: Action, _ctx: &HostCtx) -> Result<(), Failure> {
        let label = format!("{action:?}");
        app.run(action)
            .map_err(|e| Failure::assert(HOST, format!("{label}: {e}")))
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
