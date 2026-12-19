//! Real bugs from pdf.js's test files, rebuilt here: an embedded CID TrueType font without
//! `/ToUnicode` gave no text (vertical.pdf, #412); a JPEG 2000 image's own opacity channel
//! under `/SMaskInData 2` was drawn opaque (jpx_smaskindata.pdf, #414); and, with the system's
//! fonts, a substitute for a vertical Japanese font drew ー and 〜 across the column
//! (vertical_rotated_fallback_glyphs.pdf, #413; opt-in, it needs a CJK font installed).

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

pub(super) fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

pub(super) fn obj(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

pub(super) fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// A one-page document (200 x 200) drawing `content` with font F1 and image Im1 (objects 4 and 5).
fn page(content: &str, font: Vec<u8>, image: Vec<u8>, extra: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 5 0 R >> >> /Contents 6 0 R >>"),
        font,
        image,
        stream("", content.as_bytes()),
    ];
    objs.extend(extra);
    pdf(&objs)
}

/// Big-endian fields: each value in as many bytes as `widths` says.
pub(super) fn fields(out: &mut Vec<u8>, values: &[u32], widths: &[usize]) {
    for (v, w) in values.iter().zip(widths) {
        out.extend_from_slice(&v.to_be_bytes()[4 - w..]);
    }
}

/// A TrueType font of `glyphs` empty glyphs, its only character map `cmap` (Unicode, to glyph)
/// when given: what an embedding writer leaves of a CJK font, no outlines needed for its text.
pub(super) fn truetype(glyphs: u16, cmap: Option<&[(u32, u16)]>) -> Vec<u8> {
    let n = u32::from(glyphs);
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    // version, revision, checksum adjustment, magic, flags, units per em, created, modified,
    // box, mac style, smallest size, direction, short loca, glyph format.
    fields(&mut head, &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0], &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    fields(&mut hhea, &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, n], &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    fields(&mut maxp, &[0x10000, n], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..n).flat_map(|_| [0x03, 0xE8, 0, 0]).collect()));
    tables.push((b"loca", vec![0; (n as usize + 1) * 2]));
    tables.push((b"glyf", Vec::new()));
    if let Some(map) = cmap {
        // Windows Unicode full repertoire, format 12: one group a character.
        let mut c = Vec::new();
        fields(&mut c, &[0, 1, 3, 10, 12, 12, 0, 16 + 12 * map.len() as u32, 0, map.len() as u32], &[2, 2, 2, 2, 4, 2, 2, 4, 4, 4]);
        for &(ch, glyph) in map {
            fields(&mut c, &[ch, ch, u32::from(glyph)], &[4, 4, 4]);
        }
        tables.push((b"cmap", c));
    }
    tables.sort_by_key(|t| *t.0);
    let mut out = Vec::new();
    fields(&mut out, &[0x10000, tables.len() as u32, 0, 0, 0], &[4, 2, 2, 2, 2]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        fields(&mut out, &[0, offset as u32, data.len() as u32], &[4, 4, 4]);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// An embedded Adobe-Japan1 TrueType font set with Identity-V and no `/ToUnicode`, as
/// vertical.pdf's AokinMincho subset is, showing CIDs 843, 845 and 847 (あいう) down a column.
fn vertical_japanese(font: Vec<u8>) -> Vec<u8> {
    page(
        "BT /F1 24 Tf 100 180 Td <034b034d034f> Tj ET",
        obj("<< /Type /Font /Subtype /Type0 /BaseFont /KXRNCQ+AokinMincho /Encoding /Identity-V /DescendantFonts [7 0 R] >>"),
        obj("null"),
        vec![
            obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /KXRNCQ+AokinMincho /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 1 >> /DW 1000 /FontDescriptor 8 0 R >>"),
            obj("<< /Type /FontDescriptor /FontName /KXRNCQ+AokinMincho /Flags 4 /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 80 /FontFile2 9 0 R >>"),
            stream(&format!("/Length1 {}", font.len()), &font),
        ],
    )
}

fn text(bytes: Vec<u8>) -> String {
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.text_page(0).unwrap().text().chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn an_embedded_cid_truetype_font_without_tounicode_has_its_collections_text() {
    // No `cmap` either (vertical.pdf's font has none): the CIDs are Adobe-Japan1's.
    assert_eq!(text(vertical_japanese(truetype(848, None))), "あいう");
}

#[test]
fn an_embedded_fonts_own_cmap_names_its_glyphs_first() {
    // Where the font's `cmap` maps a glyph, it says what the glyph is, whatever CID shows it.
    assert_eq!(text(vertical_japanese(truetype(848, Some(&[(0x65E5, 0x34B)])))), "日いう");
}

/// A 2 x 1 RGBA JPEG 2000 image (OpenJPEG, lossless, from Pillow), its colour premultiplied
/// over green: (128, 255, 128) at opacity 128, which is white at half opacity, then (0, 255, 0)
/// at opacity 0. Its `cdef` box makes the fourth channel the opacity.
const PREMULTIPLIED_OVER_GREEN: &str = "0000000c6a5020200d0a870a00000014667479706a703220000000006a7032200000004f6a703268000000166968647200000001000000020004070700000000000f636f6c7201000000000010000000226364656600040000000000010001000000020002000000030003000100000000009d6a703263ff4fff510032000000000002000000010000000000000000000000020000000100000000000000000004070101070101070101070101ff52000c00000001000004040001ff5c00044040ff640025000143726561746564206279204f70656e4a5045472076657273696f6e20322e352e34ff90000a0000000000220001ff93df80100c5fcfb40801afdf80100c5fdf80100c5fffd9";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

#[test]
fn a_jpx_images_preblended_opacity_channel_is_its_soft_mask() {
    let image = stream("/Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /SMaskInData 2 /Matte [0 1 0]", &hex(PREMULTIPLIED_OVER_GREEN));
    // Mid-grey page, the image over it in two 100-point halves.
    let bytes = page("0.5 g 0 0 200 200 re f q 200 0 0 100 0 50 cm /Im1 Do Q", obj("null"), image, Vec::new());
    let doc = Document::from_bytes(bytes, None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let [r, g, bl] = px(&b, 50, 100);
    // White at half opacity over the grey, not the green it was preblended with.
    assert!(r.abs_diff(g) < 8 && g.abs_diff(bl) < 8 && (175..=210).contains(&g), "left half: {:?}", [r, g, bl]);
    let [r, g, bl] = px(&b, 150, 100);
    assert!(r.abs_diff(128) < 6 && g.abs_diff(128) < 6 && bl.abs_diff(128) < 6, "right half shows the page: {:?}", [r, g, bl]);
}

/// The ink's box (width, height) in pixels: what isn't white.
#[cfg(feature = "system-fonts")]
fn ink_box(b: &Bitmap) -> (u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..b.height {
        for x in 0..b.width {
            if px(b, x, y).iter().any(|&c| c < 128) {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    (x1.saturating_sub(x0), y1.saturating_sub(y0))
}

/// Opt-in (`READER_TEST_SYSTEM_FONTS=1`): it needs the system's Japanese font.
#[cfg(feature = "system-fonts")]
#[test]
fn a_substitute_draws_vertical_forms_in_a_vertical_cmap() {
    if std::env::var_os("READER_TEST_SYSTEM_FONTS").is_none() {
        return;
    }
    for code in ["30fc", "301c"] {
        let font = obj("<< /Type /Font /Subtype /Type0 /BaseFont /VerticalTest /Encoding /UniJIS-UTF16-V /DescendantFonts [7 0 R] >>");
        let cid = obj("<< /Type /Font /Subtype /CIDFontType0 /BaseFont /VerticalTest /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 6 >> /FontDescriptor 8 0 R >>");
        let desc = obj("<< /Type /FontDescriptor /FontName /VerticalTest /Flags 4 /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>");
        let bytes = page(&format!("BT /F1 120 Tf 100 180 Td <{code}> Tj ET"), font, obj("null"), vec![cid, desc]);
        let doc = Document::from_bytes(bytes, None).unwrap();
        let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        let (w, h) = ink_box(&b);
        assert!(w > 0 && h > w, "U+{code} runs down the column: {w} x {h}");
    }
}