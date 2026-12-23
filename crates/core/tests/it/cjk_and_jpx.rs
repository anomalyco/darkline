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

/// Synthetic TrueType font whose `cmap` maps each char in `chars` to a non-empty square glyph,
/// for deterministic testing of non-embedded CJK Type 0 fallback without depending on host fonts.
fn synthetic_cjk_ttf(chars: &[char]) -> Vec<u8> {
    let mut sq = Vec::new();
    fields(&mut sq, &[1, 100, 100, 900, 900, 3, 0], &[2; 7]);
    sq.extend_from_slice(&[1; 4]);
    fields(&mut sq, &[100, 800, 0, 0xFCE0, 100, 0, 800, 0], &[2; 8]);
    let sq_words = (sq.len() / 2) as u32;
    let n = (chars.len() + 1) as u32;
    let glyf: Vec<u8> = (0..chars.len()).flat_map(|_| sq.iter().copied()).collect();
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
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
    let mut loca_vals = vec![0u32, 0];
    for i in 1..=chars.len() as u32 {
        loca_vals.push(i * sq_words);
    }
    let mut loca = Vec::new();
    fields(&mut loca, &loca_vals, &vec![2; loca_vals.len()]);
    tables.push((b"loca", loca));
    tables.push((b"glyf", glyf));
    let mut sorted: Vec<(u32, u32)> = chars.iter().enumerate().map(|(i, &c)| (c as u32, (i + 1) as u32)).collect();
    sorted.sort_by_key(|&(cp, _)| cp);
    let mut cmap = Vec::new();
    fields(&mut cmap, &[0, 1, 3, 10, 12, 12, 0, 16 + 12 * sorted.len() as u32, 0, sorted.len() as u32], &[2, 2, 2, 2, 4, 2, 2, 4, 4, 4]);
    for (cp, gid) in sorted {
        fields(&mut cmap, &[cp, cp, gid], &[4, 4, 4]);
    }
    tables.push((b"cmap", cmap));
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

/// Build a 400x200 PDF drawing CJK hex `hex_text` in both page content (left half) and a
/// FreeText annotation `/AP /N` (right half) using a non-embedded Type 0 font.
fn cjk_page_and_freetext_pdf(
    base_font: &str,
    subtype: &str,
    encoding: &str,
    ordering: &str,
    hex_text: &str,
    to_unicode: Option<&[(u16, char)]>,
) -> Vec<u8> {
    let tu_ref = to_unicode.map(|_| " /ToUnicode 10 0 R").unwrap_or("");
    let page_stream = format!("0 g BT /F1 24 Tf 1 0 0 1 20 100 Tm <{hex_text}> Tj ET");
    let ap_stream = format!("0 g BT /FC 24 Tf 1 0 0 1 0 10 Tm <{hex_text}> Tj ET");
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R /Annots [8 0 R] >>"),
        obj(&format!("<< /Type /Font /Subtype /Type0 /BaseFont /{base_font} /Encoding /{encoding} /DescendantFonts [5 0 R]{tu_ref} >>")),
        obj(&format!("<< /Type /Font /Subtype /{subtype} /BaseFont /{base_font} /CIDSystemInfo << /Registry (Adobe) /Ordering ({ordering}) /Supplement 5 >> /FontDescriptor 6 0 R /DW 1000 >>")),
        obj(&format!("<< /Type /FontDescriptor /FontName /{base_font} /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>")),
        stream("", page_stream.as_bytes()),
        obj("<< /Type /Annot /Subtype /FreeText /F 4 /Rect [220 90 380 140] /BS << /W 0 >> /DA (/FC 24 Tf 0 g) /AP << /N 9 0 R >> >>"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 160 50] /Resources << /Font << /FC 4 0 R >> >>", ap_stream.as_bytes()),
    ];
    if let Some(entries) = to_unicode {
        let rows: String = entries.iter().map(|&(c, ch)| format!("<{c:04X}> <{:04X}>\n", ch as u32)).collect();
        let cmap = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def /CMapType 2 def\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n{} beginbfchar\n{rows}endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end",
            entries.len()
        );
        objs.push(stream("", cmap.as_bytes()));
    }
    pdf(&objs)
}

/// Issue #688: non-embedded Type 0 CJK fonts whose `/BaseFont` contains `Sans`, `Serif`, or
/// `Mono` (such as `QBDroidSansFallBack`, `NotoSansCJKtc`, `SourceHanSerifJP`,
/// `NotoSansMonoCJKkr`, `DroidSansFallback`) must route through the CJK fallback resolver rather
/// than a Latin standard-14 font, in both page content and FreeText `/AP` streams.
#[test]
fn non_embedded_cjk_type0_with_sans_serif_mono_draws_page_and_freetext() {
    use hayro_interpret::{
        BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
        InterpreterCache, InterpreterSettings, SoftMask, TransformExt,
        font::{FontData, FontQuery, Glyph, GlyphRun},
        hayro_syntax::Pdf,
        interpret_page,
        kurbo::{BezPath, Rect},
    };
    use std::sync::Arc;

    struct CountDrawn {
        page_outlines: usize,
        annot_outlines: usize,
    }
    impl<'a> Device<'a> for CountDrawn {
        fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
            for pg in run.glyphs() {
                if let Glyph::Outline(o) = &**pg
                    && !o.outline().is_empty()
                {
                    let x = (props.transform * pg.transform()).translation().x;
                    if x < 200.0 {
                        self.page_outlines += 1;
                    } else {
                        self.annot_outlines += 1;
                    }
                }
            }
        }
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }

    let cjk_ttf: FontData = Arc::new(synthetic_cjk_ttf(&['中', '文', '测', '试', '體', 'あ', '한']));
    let mut settings = InterpreterSettings::default();
    let base = settings.font_resolver.clone();
    settings.font_resolver = Arc::new(move |query| {
        if let FontQuery::Fallback(f) = query
            && f.character_collection.as_ref().is_some_and(|cc| cc.family.ucs2_cmap().is_some())
        {
            return Some((cjk_ttf.clone(), 0));
        }
        base(query)
    });

    struct Case<'a> {
        name: &'a str,
        subtype: &'a str,
        enc: &'a str,
        ord: &'a str,
        hex: &'a str,
        tu: Option<&'a [(u16, char)]>,
        expected: usize,
    }
    let cases = [
        Case { name: "QBDroidSansFallBack", subtype: "CIDFontType0", enc: "UniGB-UTF16-H", ord: "GB1", hex: "4E2D65876D4B8BD5", tu: None, expected: 4 },
        Case { name: "QBDroidSanzFallBack", subtype: "CIDFontType0", enc: "UniGB-UTF16-H", ord: "GB1", hex: "4E2D65876D4B8BD5", tu: None, expected: 4 },
        Case { name: "NotoSansCJKtc", subtype: "CIDFontType0", enc: "UniCNS-UTF16-H", ord: "CNS1", hex: "9AD4", tu: None, expected: 1 },
        Case { name: "SourceHanSerifJP", subtype: "CIDFontType0", enc: "UniJIS-UTF16-H", ord: "Japan1", hex: "3042", tu: None, expected: 1 },
        Case { name: "NotoSansMonoCJKkr", subtype: "CIDFontType2", enc: "UniKS-UTF16-H", ord: "Korea1", hex: "D55C", tu: None, expected: 1 },
        Case { name: "DroidSansFallback", subtype: "CIDFontType2", enc: "GBK-EUC-H", ord: "GB1", hex: "D6D0CEC4", tu: None, expected: 2 },
        Case { name: "QBDroidSansFallBack", subtype: "CIDFontType2", enc: "Identity-H", ord: "Identity", hex: "00010002", tu: Some(&[(1, '中'), (2, '文')]), expected: 2 },
    ];

    for c in &cases {
        let (name, enc, ord, expected) = (c.name, c.enc, c.ord, c.expected);
        let bytes = cjk_page_and_freetext_pdf(c.name, c.subtype, c.enc, c.ord, c.hex, c.tu);
        let pdf = Pdf::new(bytes).unwrap();
        let page = &pdf.pages()[0];
        let cache = InterpreterCache::new();
        let (w, h) = page.render_dimensions();
        let mut ctx = Context::new(
            page.initial_transform(true).to_kurbo(),
            Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
            &cache,
            page.xref(),
            settings.clone(),
        );
        let mut dev = CountDrawn { page_outlines: 0, annot_outlines: 0 };
        interpret_page(page, &mut ctx, &mut dev);
        assert_eq!(dev.page_outlines, expected, "{name} ({enc}/{ord}) page glyphs");
        assert_eq!(dev.annot_outlines, expected, "{name} ({enc}/{ord}) FreeText /AP glyphs");
    }
}

/// Non-CJK Latin Type 0 fonts (Helvetica, DejaVuSans) keep rendering and extracting cleanly.
#[test]
fn non_cjk_latin_type0_renders_and_extracts() {
    for name in ["Helvetica", "DejaVuSans"] {
        let bytes = cjk_page_and_freetext_pdf(
            name,
            "CIDFontType2",
            "Identity-H",
            "Identity",
            "000100020003",
            Some(&[(1, 'A'), (2, 'B'), (3, '3')]),
        );
        let doc = Document::from_bytes(bytes, None).unwrap();
        let tp = doc.text_page(0).unwrap();
        assert!(tp.text().contains("AB3"), "{name} extracted: {:?}", tp.text());
        let bmp = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        let left_ink = (0..200).any(|x| (0..bmp.height).any(|y| px(&bmp, x, y).iter().any(|&c| c < 128)));
        let right_ink = (200..bmp.width).any(|x| (0..bmp.height).any(|y| px(&bmp, x, y).iter().any(|&c| c < 128)));
        assert!(left_ink && right_ink, "{name} should ink both page and FreeText /AP");
    }
}

/// Opt-in (`READER_TEST_SYSTEM_FONTS=1`): end-to-end Issue #688 check with real system CJK fonts.
#[cfg(feature = "system-fonts")]
#[test]
fn qbdroidsansfallback_matches_qbdroidsanzfallback_with_system_fonts() {
    if std::env::var_os("READER_TEST_SYSTEM_FONTS").is_none() {
        return;
    }
    let sans = cjk_page_and_freetext_pdf(
        "QBDroidSansFallBack",
        "CIDFontType0",
        "UniGB-UTF16-H",
        "GB1",
        "4E2D65876D4B8BD5",
        None,
    );
    let sanz = cjk_page_and_freetext_pdf(
        "QBDroidSanzFallBack",
        "CIDFontType0",
        "UniGB-UTF16-H",
        "GB1",
        "4E2D65876D4B8BD5",
        None,
    );
    let doc_a = Document::from_bytes(sans, None).unwrap();
    let doc_b = Document::from_bytes(sanz, None).unwrap();
    assert_eq!(doc_a.text_page(0).unwrap().text(), doc_b.text_page(0).unwrap().text());
    assert!(doc_a.text_page(0).unwrap().text().contains("中文测试"));
    let bmp_a = doc_a.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let bmp_b = doc_b.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let left_ink = (0..200).any(|x| (0..bmp_a.height).any(|y| px(&bmp_a, x, y).iter().any(|&c| c < 128)));
    let right_ink = (200..bmp_a.width).any(|x| (0..bmp_a.height).any(|y| px(&bmp_a, x, y).iter().any(|&c| c < 128)));
    assert!(left_ink && right_ink, "QBDroidSansFallBack must ink page and FreeText /AP");
    assert!(bmp_a.data == bmp_b.data, "QBDroidSansFallBack must render identically to QBDroidSanzFallBack");
}