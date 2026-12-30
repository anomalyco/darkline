//! Fonts whose text or glyphs were lost or wrong, rebuilt from pdf.js's test files: a ToUnicode
//! map with a stray `>` in its header was dropped, one leaving codes out lost them, and a
//! `/ToUnicode /Identity-H` said nothing (issue11651.pdf, issue2537r.pdf, javauninstall-7r.pdf,
//! #458); Type 3 glyph names that say nothing gave no text, and a Type 3 font whose glyph units
//! are its text space's had each word on a line of its own (french_diacritics.pdf,
//! issue14999_reduced.pdf, #458, #459); a substitute drew a soft hyphen as another glyph
//! (issue9084.pdf, #460); a non-embedded CID TrueType font's glyph-ID codes were drawn as the
//! substitute's glyphs of those IDs (issue4722.pdf, #461); a font whose `head` gives its `loca`
//! a format there isn't drew nothing (issue2537r.pdf, #462); vertical text was a line a
//! character (vertical.pdf, #467); and a tiny space set off its line broke the line (#564).

use super::cjk_and_jpx::{fields, obj, pdf, stream, truetype};
use reader_core::{Bitmap, CancelToken, Document, RenderRequest, TextPage};
use std::fmt::Write as _;
use std::sync::Arc;

/// A one-page document (200 x 200) showing `content` with font F1, object 4; `objs` are
/// objects 4 on, the content stream after them.
fn page(content: &str, objs: Vec<Vec<u8>>) -> Vec<u8> {
    let at = 4 + objs.len();
    let mut all = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> >> /Contents {at} 0 R >>")),
    ];
    all.extend(objs);
    all.push(stream("", content.as_bytes()));
    pdf(&all)
}

fn text_page(bytes: Vec<u8>) -> Arc<TextPage> {
    Document::from_bytes(bytes, None).unwrap().text_page(0).unwrap()
}

fn render(bytes: Vec<u8>) -> Bitmap {
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

fn inked(b: &Bitmap) -> bool {
    b.data.chunks(4).any(|p| p[..3].iter().any(|&c| c < 128))
}

/// A ToUnicode CMap of these `bfchar` entries (two-byte code, character), its header's
/// name `name`.
fn to_unicode(name: &str, entries: &[(u16, char)]) -> Vec<u8> {
    let chars: String = entries.iter().map(|(code, c)| format!("<{code:04X}> <{:04X}>\n", *c as u32)).collect();
    let body = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /{name} def /CMapType 2 def\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n{} beginbfchar\n{chars}endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end",
        entries.len()
    );
    stream("", body.as_bytes())
}

/// A Type 0 font (object 4), Identity-H, its CIDFontType2 descendant named `name` (object 5)
/// with `descriptor` (object 6); `to_unicode` the font's `/ToUnicode` entry, if any.
fn cid_truetype(name: &str, to_unicode: Option<&str>, descriptor: &str) -> Vec<Vec<u8>> {
    let to_unicode = to_unicode.map(|t| format!("/ToUnicode {t}")).unwrap_or_default();
    vec![
        obj(&format!("<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /Identity-H /DescendantFonts [5 0 R] {to_unicode} >>")),
        obj(&format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{name} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R >>")),
        obj(&format!("<< /Type /FontDescriptor /FontName /{name} /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 {descriptor} >>")),
    ]
}

/// The same, embedding `font` (object 7); a ToUnicode stream `to_unicode` is object 8.
fn embedded(font: Vec<u8>, to_unicode: Option<Vec<u8>>) -> Vec<Vec<u8>> {
    embedded_with(font, to_unicode.as_ref().map(|_| "8 0 R"), to_unicode)
}

fn embedded_with(font: Vec<u8>, entry: Option<&str>, to_unicode: Option<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut objs = cid_truetype("ABCDEF+Embedded", entry, "/FontFile2 7 0 R");
    objs.push(stream(&format!("/Length1 {}", font.len()), &font));
    objs.extend(to_unicode);
    objs
}

#[test]
fn a_tounicode_map_with_a_stray_bracket_in_its_header_is_read() {
    // issue11651.pdf: `/CMapName /Adobe-Identity-UC>` threw away its ten mappings.
    let map = to_unicode("Adobe-Identity-UC>", &[(1, 'H'), (2, 'i')]);
    let tp = text_page(page("BT /F1 24 Tf 20 100 Td <00010002> Tj ET", embedded(truetype(3, None), Some(map))));
    assert_eq!(tp.text().trim(), "Hi");
}

#[test]
fn codes_a_tounicode_map_leaves_out_are_read_from_the_font() {
    // issue2537r.pdf: its map has a codespace only; the font's own `cmap` names every glyph.
    let map = to_unicode("Adobe-Identity-UCS", &[(1, 'H')]);
    let font = truetype(3, Some(&[('i' as u32, 2)]));
    let tp = text_page(page("BT /F1 24 Tf 20 100 Td <00010002> Tj ET", embedded(font, Some(map))));
    assert_eq!(tp.text().trim(), "Hi");
}

#[test]
fn an_identity_tounicode_reads_the_codes_as_characters() {
    // issue11915.pdf (non-embedded Arial), javauninstall-7r.pdf (embedded): `/ToUnicode /Identity-H`.
    let tp = text_page(page("BT /F1 24 Tf 20 100 Td <00480069> Tj ET", cid_truetype("Arial", Some("/Identity-H"), "")));
    assert_eq!(tp.text().trim(), "Hi");
    let tp = text_page(page("BT /F1 24 Tf 20 100 Td <524a9664> Tj ET", embedded_with(truetype(3, None), Some("/Identity-H"), None)));
    assert_eq!(tp.text().trim(), "削除");
}

/// A Type 3 font (object 4) of square glyphs, `width` wide in glyph units, named by
/// `/Differences` `diffs`, with `matrix` its FontMatrix; its glyph procedures objects 5 on.
fn type3(matrix: &str, width: u32, diffs: &[(u8, &str)]) -> Vec<Vec<u8>> {
    let (first, last) = (diffs.iter().map(|d| d.0).min().unwrap(), diffs.iter().map(|d| d.0).max().unwrap());
    let widths: Vec<String> = (first..=last).map(|_| width.to_string()).collect();
    let differences: String = diffs.iter().map(|(code, name)| format!("{code} /{name} ")).collect();
    let procs: String = diffs.iter().enumerate().map(|(i, (_, name))| format!("/{name} {} 0 R ", 5 + i)).collect();
    let glyph = format!("{width} 0 0 0 {width} {width} d1 0 0 {width} {width} re f");
    let mut objs = vec![obj(&format!(
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 {width} {width}] /FontMatrix {matrix} /CharProcs << {procs}>> /Encoding << /Type /Encoding /Differences [{differences}] >> /FirstChar {first} /LastChar {last} /Widths [{}] >>",
        widths.join(" ")
    ))];
    objs.extend(diffs.iter().map(|_| stream("", glyph.as_bytes())));
    objs
}

#[test]
fn type3_glyph_names_that_say_nothing_are_their_codes_characters() {
    // french_diacritics.pdf's dvips bitmap font (`/a224`), issue14999_reduced.pdf's `/BT`.
    let font = type3("[0.001 0 0 0.001 0 0]", 600, &[(65, "a65"), (66, "BT"), (224, "a224")]);
    let tp = text_page(page("BT /F1 24 Tf 20 100 Td (AB\\340) Tj ET", font));
    assert_eq!(tp.text().trim(), "ABà");
}

#[test]
fn a_type3_font_in_its_own_text_space_keeps_its_words_on_one_line() {
    // issue14999_reduced.pdf: FontMatrix [1 0 0 -1] set at 0.12 points, letters 50 units wide.
    let font = type3("[1 0 0 -1 0 0]", 50, &[(65, "A"), (66, "B"), (67, "C"), (68, "D")]);
    let tp = text_page(page("BT /F1 0.12 Tf 1 0 0 -1 10 100 Tm (AB) Tj 20 0 Td (CD) Tj ET", font));
    assert_eq!(tp.text().trim(), "AB CD");
    assert_eq!(tp.lines.len(), 1);
}

#[test]
fn a_substitute_draws_a_soft_hyphen_as_a_hyphen() {
    // issue9084.pdf: ArialMT's `<0010>` is U+00AD; it was drawn as the standard font's glyph 16.
    let shown = |c: char| render(page("BT /F1 60 Tf 40 80 Td <0010> Tj ET", [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![to_unicode("Adobe-Identity-UCS", &[(0x10, c)])]].concat()));
    let soft = shown('\u{00AD}');
    assert!(inked(&soft));
    assert!(soft.data == shown('-').data, "a soft hyphen isn't drawn as a hyphen");
}

/// issue2840.pdf: Arial's Cyrillic, which the standard font in its place lacks. Without the
/// system's fonts it's drawn as nothing, not as the standard font's glyph of that ID; with them
/// (opt-in, `READER_TEST_SYSTEM_FONT_CYRILLIC`, as that needs Arial, Liberation Sans or Arimo),
/// with the system's.
#[test]
fn a_character_the_standard_font_lacks_is_drawn_with_the_systems_or_not_at_all() {
    let content = "BT /F1 60 Tf 40 80 Td <0010> Tj ET";
    let drawn = render(page(content, [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![to_unicode("Adobe-Identity-UCS", &[(0x10, 'Д')])]].concat()));
    if !cfg!(feature = "system-fonts") {
        assert!(!inked(&drawn), "drawn as another glyph");
    } else if std::env::var_os("READER_TEST_SYSTEM_FONT_CYRILLIC").is_some() {
        // Not as the code's glyph without the map, whichever font that's drawn in.
        assert!(inked(&drawn) && drawn.data != render(page(content, cid_truetype("ArialMT", None, ""))).data, "drawn as nothing, or not as itself");
    }
}

#[test]
fn a_non_embedded_cid_truetype_fonts_codes_are_its_glyph_ids() {
    // issue4722.pdf: CenturyGothic,Bold, no ToUnicode, `<0027>` is D in the standard Macintosh order.
    let content = "BT /F1 40 Tf 20 80 Td <002700280036> Tj ET";
    let tp = text_page(page(content, cid_truetype("CenturyGothic,Bold", None, "")));
    assert_eq!(tp.text().trim(), "DES");
    let mapped = [cid_truetype("CenturyGothic,Bold", Some("7 0 R"), ""), vec![to_unicode("Adobe-Identity-UCS", &[(0x27, 'D'), (0x28, 'E'), (0x36, 'S')])]].concat();
    assert!(render(page(content, cid_truetype("CenturyGothic,Bold", None, ""))).data == render(page(content, mapped)).data, "glyph IDs drawn as other glyphs than their characters'");
}

/// A TrueType font of three glyphs, the third a square, its `loca` in long offsets while its
/// `head` says `loca_format`; its `cmap` maps L to the square.
fn square_font(loca_format: u32) -> Vec<u8> {
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    fields(&mut head, &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, loca_format, 0], &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    fields(&mut hhea, &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 3], &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    fields(&mut maxp, &[0x10000, 3], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..3).flat_map(|_| [0x03, 0xE8, 0, 0]).collect()));
    // One contour, four on-curve points: (100, 0), (600, 0), (600, 700), (100, 700).
    let mut glyf = Vec::new();
    fields(&mut glyf, &[1, 100, 0, 600, 700, 3, 0, 0x0101_0101, 100, 500, 0, 0xFE0C, 0, 0, 700, 0], &[2, 2, 2, 2, 2, 2, 2, 4, 2, 2, 2, 2, 2, 2, 2, 2]);
    let mut loca = Vec::new();
    fields(&mut loca, &[0, 0, 0, glyf.len() as u32], &[4, 4, 4, 4]);
    tables.push((b"loca", loca));
    tables.push((b"glyf", glyf));
    let mut cmap = Vec::new();
    fields(&mut cmap, &[0, 1, 3, 10, 12, 12, 0, 28, 0, 1, 'L' as u32, 'L' as u32, 2], &[2, 2, 2, 2, 4, 2, 2, 4, 4, 4, 4, 4, 4]);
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

#[test]
fn a_font_whose_head_gives_its_loca_a_format_there_isnt_draws_its_glyphs() {
    // issue2537r.pdf's Helvetica-Bold subset says 256; its offsets are long. Its ToUnicode map has
    // a codespace only: the text is its own cmap's.
    let content = "BT /F1 100 Tf 40 60 Td <0002> Tj ET";
    let empty = || Some(to_unicode("Adobe-Identity-UCS", &[]));
    let drawn = render(page(content, embedded(square_font(256), empty())));
    assert!(inked(&drawn), "the glyph drew nothing");
    assert!(drawn.data == render(page(content, embedded(square_font(1), empty()))).data);
    assert_eq!(text_page(page(content, embedded(square_font(256), empty()))).text().trim(), "L");
}

/// vertical.pdf's setup (an embedded Adobe-Japan1 TrueType font, Identity-V, no ToUnicode):
/// CIDs 843, 845 and 847 (あいう) down a column at x = 100, and 843 again at x = 60.
fn columns() -> Vec<u8> {
    let font = truetype(848, None);
    page(
        "BT /F1 24 Tf 100 180 Td <034b034d034f> Tj ET BT /F1 24 Tf 60 180 Td <034b> Tj ET",
        vec![
            obj("<< /Type /Font /Subtype /Type0 /BaseFont /KXRNCQ+AokinMincho /Encoding /Identity-V /DescendantFonts [5 0 R] >>"),
            obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /KXRNCQ+AokinMincho /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 1 >> /DW 1000 /FontDescriptor 6 0 R >>"),
            obj("<< /Type /FontDescriptor /FontName /KXRNCQ+AokinMincho /Flags 4 /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 80 /FontFile2 7 0 R >>"),
            stream(&format!("/Length1 {}", font.len()), &font),
        ],
    )
}

#[test]
fn a_vertical_column_is_one_line() {
    let tp = text_page(columns());
    assert_eq!(tp.text(), "あいう\nあ");
    assert_eq!(tp.lines.len(), 2);
    // あ's cell: an em about its vertical origin at (100, 20), down to the next one.
    let b = tp.chars[0].quad.bbox();
    assert!([b.x0 - 88.0, b.y0 - 20.0, b.x1 - 112.0, b.y1 - 44.0].iter().all(|d| d.abs() < 0.1), "{b:?}");
}

/// #564: WPS sets the space after a colon or a closing bracket at 0.94 pt, at the line's top. The
/// line broke in two around it, and Markdown export moved the half after it out of its paragraph.
#[test]
fn a_tiny_space_set_off_the_line_keeps_the_line_whole() {
    let content = "BT /F1 10 Tf 1 0 0 1 20 100 Tm (Notes:) Tj ET BT /F1 0.94 Tf 1 0 0 1 49 108 Tm ( ) Tj ET BT /F1 10 Tf 1 0 0 1 55 100 Tm (first) Tj ET";
    let tp = text_page(page(content, vec![obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")]));
    assert_eq!(tp.lines.len(), 1, "{:?}", tp.text());
    assert_eq!(tp.text().trim(), "Notes: first");
}

#[test]
fn type3_fonts_with_distinct_tounicode_keep_their_text_and_equivalent_dicts_render_identically() {
    let glyph = stream("", b"700 0 0 0 500 700 d1 0 0 500 700 re f");
    let widths = obj("[700]");
    let cmap = |hex: &str| {
        let body = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Test-Unicode def /CMapType 2 def\n\
             1 begincodespacerange <00> <FF> endcodespacerange\n\
             1 beginbfchar <00> <{hex}> endbfchar\n\
             endcmap CMapName currentdict /CMap defineresource pop end end"
        );
        stream("", body.as_bytes())
    };
    let make_doc = |f2_dict: &str| {
        // Objects: 1=Catalog, 2=Pages, 3=Page, 4=glyph, 5=widths, 6=cmapA1, 7=cmapA2, 8=cmapB,
        // 9=F1, 10=F2, 11=F3, 12=Contents.
        let content = "BT /F1 18 Tf 20 100 Td <00> Tj /F2 18 Tf 20 0 Td <00> Tj /F3 18 Tf 20 0 Td <00> Tj ET";
        let objs = vec![
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 9 0 R /F2 10 0 R /F3 11 0 R >> >> /Contents 12 0 R >>"),
            glyph.clone(),
            widths.clone(),
            cmap("0041"),
            cmap("0041"),
            cmap("0042"),
            obj("<< /Type /Font /Subtype /Type3 /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 0 /LastChar 0 /Widths 5 0 R /Encoding << /Type /Encoding /Differences [0 /C0] >> /CharProcs << /C0 4 0 R >> /Resources << >> /ToUnicode 6 0 R >>"),
            obj(f2_dict),
            obj("<< /Type /Font /Subtype /Type3 /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 0 /LastChar 0 /Widths 5 0 R /Encoding << /Type /Encoding /Differences [0 /C0] >> /CharProcs << /C0 4 0 R >> /Resources << >> /ToUnicode 8 0 R >>"),
            stream("", content.as_bytes()),
        ];
        pdf(&objs)
    };

    let shared = make_doc("<< /Type /Font /Subtype /Type3 /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 0 /LastChar 0 /Widths 5 0 R /Encoding << /Type /Encoding /Differences [0 /C0] >> /CharProcs << /C0 4 0 R >> /Resources << >> /ToUnicode 6 0 R >>");
    let tabs_and_dup_cmap = make_doc("<<\t/Type\t/Font\t/Subtype\t/Type3\t/FontMatrix\t[0.001\t0\t0\t0.001\t0\t0]\t/FirstChar\t0\t/LastChar\t0\t/Widths\t5\t0\tR\t/Encoding\t<<\t/Type\t/Encoding\t/Differences\t[0\t/C0]\t>>\t/CharProcs\t<<\t/C0\t4\t0\tR\t>>\t/Resources\t<<\t>>\t/ToUnicode\t7\t0\tR\t>>");

    let bmp_shared = render(shared.clone());
    let bmp_equiv = render(tabs_and_dup_cmap.clone());
    assert!(inked(&bmp_shared));
    assert_eq!(bmp_shared.data, bmp_equiv.data);

    let tp_shared = text_page(shared);
    let tp_equiv = text_page(tabs_and_dup_cmap);
    // F1 ('A'), F2 ('A', equivalent dict with tabs + duplicate CMap), F3 ('B', distinct CMap).
    assert_eq!(tp_shared.text().replace(' ', ""), "AAB");
    assert_eq!(tp_equiv.text().replace(' ', ""), "AAB");
}

#[test]
fn direct_type0_font_with_large_widths_and_many_aliases_renders_cleanly() {
    let font = square_font(1);
    let widths = "1000 ".repeat(5000);
    let aliases = (0..251).map(|i| format!("/F{i} 4 0 R")).collect::<Vec<_>>().join(" ");
    let mut content = String::from("BT\n");
    for i in 0..2000 {
        writeln!(content, "/F{} 12 Tf", i % 251).unwrap();
    }
    content.push_str("50 50 Td <0002> Tj ET");
    let descendant = format!(
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /BigFont /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 5 0 R /W [0 [{widths}]] >>"
    );
    let bytes = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << {aliases} >> >> /Contents 7 0 R >>"
        )),
        obj(&format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /BigFont /Encoding /Identity-H /DescendantFonts [ {descendant} ] >>"
        )),
        obj("<< /Type /FontDescriptor /FontName /BigFont /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 6 0 R >>"),
        stream(&format!("/Length1 {}", font.len()), &font),
        stream("", content.as_bytes()),
    ]);
    assert!(inked(&render(bytes)));
}

/// The three-glyph square font, its long loca offsets descending after the first glyph.
fn non_monotonic_square_font() -> Vec<u8> {
    let mut font = square_font(1);
    let tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let (mut glyf_len, mut loca_at) = (0u32, 0usize);
    for record in (12..12 + 16 * tables).step_by(16) {
        let offset = u32::from_be_bytes(font[record + 8..record + 12].try_into().unwrap()) as usize;
        let length = u32::from_be_bytes(font[record + 12..record + 16].try_into().unwrap());
        let tag = &font[record..record + 4];
        if tag == &b"glyf"[..] {
            glyf_len = length;
        } else if tag == &b"loca"[..] {
            loca_at = offset;
        }
    }
    for (i, value) in [0, glyf_len, 0, glyf_len].into_iter().enumerate() {
        font[loca_at + 4 * i..loca_at + 4 * i + 4].copy_from_slice(&value.to_be_bytes());
    }
    font
}

#[test]
fn an_embedded_font_with_non_monotonic_loca_offsets_renders_its_glyphs() {
    let content = "BT /F1 100 Tf 40 60 Td <0002> Tj ET";
    let empty = || Some(to_unicode("Adobe-Identity-UCS", &[]));
    let drawn = render(page(content, embedded(non_monotonic_square_font(), empty())));
    let faithful = render(page(content, embedded(square_font(1), empty())));
    assert!(inked(&drawn));
    assert!(drawn.data == faithful.data, "non-monotonic loca changed the rendered glyph");
}

/// A ToUnicode CMap supporting multi-codepoint `bfchar` entries (such as shaped clusters).
fn to_unicode_strings(entries: &[(u16, &str)]) -> Vec<u8> {
    let mut chars = String::new();
    for &(code, text) in entries {
        let hex: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
        writeln!(chars, "<{code:04X}> <{hex}>").unwrap();
    }
    let body = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /ActualText-Test def /CMapType 2 def\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n{} beginbfchar\n{chars}endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end",
        entries.len()
    );
    stream("", body.as_bytes())
}

/// TrueType font with per-glyph advance widths (in 1000-unit em space), so tests can construct
/// zero-advance combining mark glyphs alongside positive-advance base glyphs.
fn truetype_widths(advances: &[u16]) -> Vec<u8> {
    let n = advances.len() as u32;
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
    let hmtx: Vec<u8> = advances.iter().flat_map(|&w| [w.to_be_bytes()[0], w.to_be_bytes()[1], 0, 0]).collect();
    tables.push((b"hmtx", hmtx));
    tables.push((b"loca", vec![0; (advances.len() + 1) * 2]));
    tables.push((b"glyf", Vec::new()));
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

/// Like `page`, with extra `/Resources` entries (e.g. `/Properties << /P1 ... >>`).
fn page_with_resources(resources_extra: &str, content: &str, objs: Vec<Vec<u8>>) -> Vec<u8> {
    let at = 4 + objs.len();
    let mut all = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> {resources_extra} >> /Contents {at} 0 R >>"
        )),
    ];
    all.extend(objs);
    all.push(stream("", content.as_bytes()));
    pdf(&all)
}

/// Embedded CIDFontType2 with explicit PDF `/W` advance widths (so zero-advance combining marks
/// have true 0 advance in PDF glyph space rather than `/DW 1000`).
fn embedded_with_widths(advances: &[u16], to_unicode: Vec<u8>) -> Vec<Vec<u8>> {
    let font = truetype_widths(advances);
    let w_list: String = advances.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(" ");
    vec![
        obj("<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Shaped /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 8 0 R >>"),
        obj(&format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Shaped /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /W [0 [{w_list}]] /FontDescriptor 6 0 R >>"
        )),
        obj("<< /Type /FontDescriptor /FontName /ABCDEF+Shaped /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>"),
        stream(&format!("/Length1 {}", font.len()), &font),
        to_unicode,
    ]
}

#[test]
fn actual_text_reads_devanagari_clusters_and_joint_highlight_boxes() {
    // #783: Typst reuses glyph 1 (ToUnicode "दा") inside "दी" (<0001><0003>), and macOS draws
    // left-side matra "ि" (<0004>) visually before "ह" (<0005>) inside "हि".
    // Glyph 2 has no ToUnicode (matching Typst where `\001` maps to "दा" and `\002` is unmapped),
    // verifying `drawn == actual` still coalesces to include glyph 2's advance width without a gap.
    let map = to_unicode_strings(&[(1, "दा"), (3, "ी"), (4, "ि"), (5, "ह")]);
    let content = "\
BT /F1 16 Tf 1 0 0 1 20 100 Tm \
/Span << /MCID 0 >> BDC \
/Span << /ActualText <FEFF0926093E> >> BDC <00010002> Tj EMC \
/Span << /ActualText <FEFF09260940> >> BDC <00010003> Tj EMC \
EMC \
1 0 0 1 60 100 Tm \
/Span << /ActualText <FEFF0939093F> >> BDC <00040005> Tj EMC \
ET";
    let tp = text_page(page(content, embedded_with_widths(&[500, 600, 300, 300, 300, 600], map)));
    assert_eq!(tp.text().trim(), "दादी हि");
    let hits = tp.find("दादी", reader_core::SearchOptions::default());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rects.len(), 1);
    // "दा" (600+300) + "दी" (600+300) = 1800 units at 16pt = 28.8pt joint width (not 1 glyph).
    let w = hits[0].rects[0].width();
    assert!(w > 24.0 && w < 32.0, "expected joint highlight width ~28.8pt, got {w}");
    assert_eq!(tp.find("हि", reader_core::SearchOptions::default()).len(), 1);
}

#[test]
fn actual_text_reads_vowelled_arabic_dedups_zero_advance_mark_and_keeps_bidi_order() {
    // #783: Typst draws Arabic shadda (glyph 1, advance 0, ToUnicode "نّ") inside its own
    // /ActualText "دّ" right beside base DAL (glyph 2, positive advance, ToUnicode "دّ").
    let map = to_unicode_strings(&[(1, "نّ"), (2, "دّ"), (3, "ج"), (4, "ت"), (5, "ي")]);
    // Visual left-to-right: ي (x=20), ت (x=28), zero-adv mark دّ (x=36), base دّ (x=36), ج (x=44).
    let content = "\
BT /F1 16 Tf \
1 0 0 1 20 100 Tm <0005> Tj \
1 0 0 1 28 100 Tm <0004> Tj \
/Span << /ActualText <FEFF062F0651> >> BDC 1 0 0 1 36 101 Tm <0001> Tj EMC \
1 0 0 1 36 100 Tm <0002> Tj \
1 0 0 1 44 100 Tm <0003> Tj \
ET";
    let tp = text_page(page(content, embedded_with_widths(&[500, 0, 500, 500, 500, 500], map)));
    assert_eq!(tp.text().trim(), "جدّتي");
    assert_eq!(tp.find("جدّتي", reader_core::SearchOptions::default()).len(), 1);
}

#[test]
fn actual_text_supports_named_properties_utf16le_utf8_bom_and_pdfdoc_encoding() {
    // Named /Properties indirect resource (/Span /P1 BDC -> 9 0 R), UTF-16LE BOM, UTF-8 BOM
    // (PDF 2.0), and PDFDocEncoding over an unmapped ligature glyph.
    let map = to_unicode_strings(&[(1, "ि"), (2, "ह"), (3, "ि"), (4, "क")]);
    let mut objs = embedded_with_widths(&[500, 300, 600, 300, 600, 600, 600], map);
    objs.push(obj("<< /ActualText <FEFF0939093F> >>")); // object 9 (indirect /P1)
    let content = "\
BT /F1 16 Tf \
1 0 0 1 20 100 Tm /Span /P1 BDC <00010002> Tj EMC \
1 0 0 1 50 100 Tm /Span << /ActualText <EFBBBFE0A495E0A4BF> >> BDC <00030004> Tj EMC \
1 0 0 1 80 100 Tm /Span << /ActualText <FFFE26094009> >> BDC <0006> Tj EMC \
1 0 0 1 110 100 Tm /Span << /ActualText (fi) >> BDC <0005> Tj EMC \
ET";
    let bytes = page_with_resources("/Properties << /P1 9 0 R >>", content, objs);
    let tp = text_page(bytes);
    assert_eq!(tp.text().trim(), "हि कि दी fi");
}

/// TeX's fonts map their hyphen to U+00AD: a CV's "Front-end" was read "Front\u{AD}end", which Find
/// couldn't find as it's printed and copied without its hyphen.
#[test]
fn a_soft_hyphen_drawn_inside_a_line_is_a_hyphen() {
    let letters: Vec<(u16, char)> = ('a'..='z').chain([' ']).map(|c| (c as u16, c)).chain([(0x2d, '\u{AD}')]).collect();
    let hex = |s: &str| s.chars().map(|c| format!("{:04X}", c as u32)).collect::<String>();
    let content = format!("BT /F1 6 Tf 10 120 Td <{}> Tj 0 -8 Td <{}> Tj ET", hex("front-end may - june cloud-"), hex("native"));
    let tp = text_page(page(&content, [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![to_unicode("Adobe-Identity-UCS", &letters)]].concat()));
    assert_eq!(tp.text(), "front-end may - june cloud\u{AD}\nnative");
    for q in ["front-end", "may - june", "cloudnative"] {
        assert_eq!(tp.find(q, reader_core::SearchOptions::default()).len(), 1, "{q}");
    }

    // 90-degree rotated line with mid-line drawn U+00AD still becomes '-'.
    let rot_content = format!("BT /F1 6 Tf 0 1 -1 0 100 20 Tm <{}> Tj ET", hex("front-end"));
    let tp_rot = text_page(page(&rot_content, [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![to_unicode("Adobe-Identity-UCS", &letters)]].concat()));
    assert_eq!(tp_rot.text(), "front-end");
    assert_eq!(tp_rot.find("front-end", reader_core::SearchOptions::default()).len(), 1);

    // Zero-width undrawn soft hyphen (/W [45 [0]]) must NOT turn into '-'.
    let mut zero_w = cid_truetype("ArialMT", Some("7 0 R"), "");
    zero_w[1] = obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ArialMT /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /W [45 [0]] >>");
    zero_w.push(to_unicode("Adobe-Identity-UCS", &letters));
    let tp_zero = text_page(page(&format!("BT /F1 6 Tf 10 120 Td <{}> Tj ET", hex("foo-bar")), zero_w));
    assert!(!tp_zero.text().contains('-'), "zero-width U+00AD became '-': {:?}", tp_zero.text());
    assert_eq!(tp_zero.find("foobar", reader_core::SearchOptions::default()).len(), 1);

    // Line-end drawn U+00AD followed by a trailing invisible (U+200E) stays a line-end soft hyphen.
    let map_trail = to_unicode(
        "Adobe-Identity-UCS",
        &[('P' as u16, 'P'), ('D' as u16, 'D'), ('F' as u16, 'F'), ('S' as u16, 'S'), ('p' as u16, 'p'), ('e' as u16, 'e'), ('c' as u16, 'c'), (0x2d, '\u{AD}'), (0x2e, '\u{200E}')],
    );
    let trail_content = format!("BT /F1 6 Tf 10 120 Td <{}> Tj 0 -8 Td <{}> Tj ET", hex("PDF-."), hex("Spec"));
    let tp_trail = text_page(page(&trail_content, [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![map_trail]].concat()));
    assert!(tp_trail.text().contains("PDF\u{AD}"), "trailing invisible turned line-end soft hyphen into '-': {:?}", tp_trail.text());
    assert_eq!(tp_trail.find("PDFSpec", reader_core::SearchOptions::default()).len(), 1);

    // Drawn U+00AD between digits on a Hebrew RTL line keeps numeric range order (1990-2000).
    let rtl_map = to_unicode(
        "Adobe-Identity-UCS",
        &[(1, 'ש'), (2, 'ל'), (3, 'ו'), (4, 'ם'), (5, ' '), (6, '1'), (7, '9'), (8, '0'), (9, '2'), (0x2d, '\u{AD}')],
    );
    let rtl_content = "BT /F1 10 Tf 10 120 Td <0006000700070008002D000900080008000800050004000300020001> Tj ET";
    let tp_rtl = text_page(page(rtl_content, [cid_truetype("ArialMT", Some("7 0 R"), ""), vec![rtl_map]].concat()));
    assert!(tp_rtl.text().contains("1990-2000"), "RTL numeric range reversed: {:?}", tp_rtl.text());
}

#[test]
fn actual_text_preserves_soft_hyphen_and_blocks_spoofing_and_malformed_bdc() {
    let helv = vec![obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")];
    // Soft hyphen U+00AD over drawn '-' joins even before uppercase "Spec" in search.
    let soft_pdf = page(
        "BT /F1 12 Tf 20 120 Td (PDF) Tj /Span << /ActualText <FEFF00AD> >> BDC (-) Tj EMC ET \
         BT /F1 12 Tf 20 100 Td (Spec) Tj ET",
        helv.clone(),
    );
    let tp_soft = text_page(soft_pdf);
    assert!(tp_soft.text().contains('\u{00AD}'), "expected soft hyphen in {:?}", tp_soft.text());
    assert_eq!(tp_soft.find("PDFSpec", reader_core::SearchOptions::default()).len(), 1);

    // Spoofed Latin / whitespace / punctuation / case / combining mark / invisible Cf / ZWNJ over
    // `@` / LaTeX formula / empty / tab / soft-hyphen over real letters must NOT hide drawn text.
    let spoof_pdf = page(
        "BT /F1 12 Tf 20 175 Td \
         /Span << /ActualText (Hello) >> BDC (Confidential) Tj EMC \
         ( ) Tj \
         /Span << /ActualText (S E C R E T) >> BDC (SECRET) Tj EMC \
         ( ) Tj \
         /Span << /ActualText (S.E.C.R.E.T) >> BDC (SECRET) Tj EMC \
         0 -18 Td \
         /Span << /ActualText (secret) >> BDC (SECRET) Tj EMC \
         ( ) Tj \
         /Span << /ActualText <FEFF0053030100450043005200450054> >> BDC (SECRET) Tj EMC \
         ( ) Tj \
         /Span << /ActualText <FEFF0053206200450043005200450054> >> BDC (SECRET) Tj EMC \
         0 -18 Td \
         /Span << /ActualText <FEFF06270644> >> BDC (Hidden) Tj EMC \
         ( ) Tj \
         (a) Tj /Span << /ActualText <FEFF200C> >> BDC (@) Tj EMC (b.com) Tj \
         ( ) Tj \
         /Span << /ActualText ($\\\\alpha^2$) >> BDC (x2) Tj EMC \
         ( ) Tj \
         /Span << /ActualText ($x^2$) >> BDC (x2) Tj EMC \
         0 -18 Td \
         /Span << /ActualText () >> BDC (Open) Tj EMC \
         /Span << /ActualText <FEFF0009> >> BDC ( ) Tj EMC \
         /Span << /ActualText <FEFF00AD> >> BDC (Keep) Tj EMC \
         ET",
        helv.clone(),
    );
    let tp_spoof = text_page(spoof_pdf);
    let text = tp_spoof.text();
    for expected in ["Confidential", "Hidden", "a@b.com", "x2", "Open Keep"] {
        assert!(text.contains(expected), "missing {expected:?} in {text:?}");
    }
    assert_eq!(
        tp_spoof.find("SECRET", reader_core::SearchOptions { case_sensitive: true, ..Default::default() }).len(),
        5,
        "all 5 spoofed SECRET spans must remain searchable: {text:?}"
    );
    assert!(!text.contains("Hello") && !text.contains("alpha") && !text.contains('$'), "spoofed ActualText leaked into {text:?}");

    // Unmapped glyph + mapped word subsequence bypass (`\0SECRET` -> `SxExCxRxExT`) must be blocked.
    let unmapped_spoof = page(
        "BT /F1 12 Tf 20 100 Td /Span << /ActualText (SxExCxRxExT) >> BDC <0006000100020003000400020005> Tj EMC ET",
        embedded_with_widths(
            &[500, 500, 500, 500, 500, 500, 0],
            to_unicode_strings(&[(1, "S"), (2, "E"), (3, "C"), (4, "R"), (5, "T")]),
        ),
    );
    let tp_unm = text_page(unmapped_spoof);
    assert_eq!(tp_unm.text().trim(), "SECRET");

    // Malformed unbalanced EMC, empty-glyph BDC, multi-line BDC over unmapped glyphs (must NOT
    // coalesce across lines even though `should_use_actual` accepts unmapped glyphs), and unclosed
    // BDC over unmapped glyph at EOF (must NOT resolve without EMC).
    let malformed = page(
        "EMC /Span << /ActualText (ghost) >> BDC EMC \
         /Span << /ActualText (MergedLines) >> BDC \
         BT /F1 12 Tf 20 140 Td <0001> Tj ET \
         BT /F1 12 Tf 20 100 Td <0001> Tj ET \
         EMC \
         /Span << /ActualText (Unclosed) >> BDC BT /F1 12 Tf 20 60 Td <0001> Tj ET",
        embedded_with_widths(&[500, 500], to_unicode_strings(&[])),
    );
    let tp_mal = text_page(malformed);
    let mal_text = tp_mal.text();
    assert!(!mal_text.contains("ghost") && !mal_text.contains("MergedLines") && !mal_text.contains("Unclosed"), "malformed BDC leaked: {mal_text:?}");
}

#[test]
fn actual_text_handles_zero_advance_words_bidi_mixed_form_scoping_and_styled_cover() {
    // 1. All-caps word with doubled letters over zero-advance unmapped glyph (must NOT drop 'O'
    //    into "BOK") and distinct consecutive clusters in a zero-advance font ("दादा").
    let map = to_unicode_strings(&[(2, "दा")]);
    let zero_pdf = page(
        "BT /F1 16 Tf \
         1 0 0 1 20 140 Tm /Span << /ActualText (BOOK) >> BDC <0001> Tj EMC \
         1 0 0 1 20 100 Tm /Span << /ActualText <FEFF0926093E> >> BDC <0002> Tj EMC \
         1 0 0 1 28 100 Tm /Span << /ActualText <FEFF0926093E> >> BDC <0002> Tj EMC \
         ET",
        embedded_with_widths(&[500, 0, 0], map),
    );
    let tp_zero = text_page(zero_pdf);
    assert!(tp_zero.text().contains("BOOK"), "doubled letter lost: {:?}", tp_zero.text());
    assert!(tp_zero.text().contains("दादा"), "zero-advance repeated cluster lost: {:?}", tp_zero.text());

    // 2. Multi-character BiDi `/ActualText`: leading punctuation "(مصر)", mixed RTL+LTR "حرف AB",
    //    mixed RTL+digits "عدد 123", and mixed LTR+RTL "Hello مرحبا".
    let utf16_hex = |s: &str| {
        let mut h = String::from("FEFF");
        for u in s.encode_utf16() {
            write!(h, "{u:04X}").unwrap();
        }
        h
    };
    let bidi_content = format!(
        "BT /F1 12 Tf \
         1 0 0 1 20 160 Tm /Span << /ActualText <{}> >> BDC <0001> Tj EMC \
         1 0 0 1 20 130 Tm /Span << /ActualText <{}> >> BDC <0001> Tj EMC \
         1 0 0 1 20 100 Tm /Span << /ActualText <{}> >> BDC <0001> Tj EMC \
         1 0 0 1 20 70 Tm /Span << /ActualText <{}> >> BDC <0001> Tj EMC \
         ET",
        utf16_hex("(مصر)"),
        utf16_hex("حرف AB"),
        utf16_hex("عدد 123"),
        utf16_hex("Hello مرحبا"),
    );
    let tp_bidi = text_page(page(&bidi_content, embedded_with_widths(&[500, 3000], to_unicode_strings(&[]))));
    let bidi_text = tp_bidi.text();
    let lines: Vec<&str> = bidi_text.lines().map(str::trim).collect();
    assert_eq!(lines, vec!["(مصر)", "حرف AB", "عدد 123", "Hello مرحبا"]);

    // 3. Form XObject scoping: stray EMC inside Form XObject must NOT close enclosing page
    //    `/ActualText`, and unclosed BDC inside Form XObject must NOT leak into caller.
    let map_form = to_unicode_strings(&[(1, "ि"), (2, "ह")]);
    let mut objs = embedded_with_widths(&[500, 300, 600], map_form);
    // obj 9: Form XObject with stray EMC and unclosed BDC
    objs.push(stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 200 200]",
        b"EMC /Span << /ActualText (Leaked) >> BDC",
    ));
    let form_content = "\
/Span << /ActualText <FEFF0939093F> >> BDC \
/Fm1 Do \
BT /F1 16 Tf 1 0 0 1 20 120 Tm <00010002> Tj ET \
EMC \
q 0 0 0 rg 15 100 40 50 re f Q";
    let form_bytes = page_with_resources("/XObject << /Fm1 9 0 R >>", form_content, objs);
    let doc = Document::from_bytes(form_bytes, None).unwrap();
    // Exercise both `text_page` and `styled_page` (including `remove_cell`/`add_cell` + opaque fill cover).
    let tp_form = doc.text_page(0).unwrap();
    assert_eq!(tp_form.text().trim(), "हि");
    let (tp_styled, content_styled) = doc.styled_page(0).unwrap();
    assert_eq!(tp_styled.text().trim(), "हि");
    assert_eq!(content_styled.glyphs.len(), 1);
    assert!(content_styled.glyphs[0].covered, "opaque fill after ActualText EMC must cover coalesced glyph");
}

#[test]
fn a_graphics_state_font_survives_unstyled_text_extraction_with_other_keys() {
    // No `Tf`: only `/G gs` sets the font, beside non-font keys that a text-only device skips.
    let bytes = page_with_resources(
        "/ExtGState << /G << /LW 2 /ca 0.5 /BM /Multiply /Font [4 0 R 12] >> >>",
        "q /G gs BT (Hi) Tj ET Q",
        vec![obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")],
    );
    let tp = text_page(bytes);
    assert_eq!(tp.text().trim(), "Hi");
    assert!((tp.chars[0].size - 12.0).abs() < 0.01, "font size {}", tp.chars[0].size);
}

#[test]
fn fill_stroke_and_even_odd_clip_operators_keep_text_exclusion() {
    for op in ["W f", "W S", "W* B"] {
        let content = format!(
            "0 0 100 100 re {op} BT /F1 12 Tf 10 80 Td (inside) Tj ET BT /F1 12 Tf 130 80 Td (outside) Tj ET"
        );
        let bytes = page(&content, vec![obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")]);
        let tp = text_page(bytes);
        assert_eq!(tp.text().split_whitespace().collect::<Vec<_>>(), ["inside"], "{op}");
    }
}

/// TeX's older fonts draw an accented letter as two glyphs: "Schrödinger" was read "Schr¨odinger",
/// and searching for it found nothing.
#[test]
fn an_accent_drawn_on_its_letter_is_read_as_one_character() {
    // Every glyph half an em wide, the dotless i (code 1) 0.278 em.
    let widths = "278 ".to_string() + &"500 ".repeat(254);
    let font = obj(&format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /FirstChar 1 /LastChar 255 /Widths [{widths}] /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [1 /dotlessi /dotlessj /breve /caron /dotaccent /ring /hungarumlaut /ogonek] >> >>"
    ));
    let read = |ops: &str| text_page(page(&format!("BT /F1 10 Tf 10 100 Td {ops} ET"), vec![font.clone()]));
    // As TeX sets it: the accent centred on the letter's place, then the letter.
    let on = |accent: &str, letter: &str| format!("[({accent}) 500 ({letter})] TJ ");

    let accents = [("`", "a"), ("\\264", "e"), ("\\210", "\\002"), ("\\230", "n"), ("\\257", "a"), ("\\003", "g"), ("\\005", "z"), ("\\250", "u"), ("\\006", "a"), ("\\007", "o"), ("\\004", "c"), ("\\270", "c"), ("\\010", "a")];
    assert_eq!(read(&accents.map(|(a, l)| on(a, l)).concat()).text(), "àéĵñāğżüåőčçą");
    // A cedilla goes on a capital after it, and "´", wider than "ı", leaves the space after "así" open.
    assert_eq!(read("[(S) 500 (\\270)] TJ (ahin) Tj").text(), "Şahin");
    assert_eq!(read("[(as) 111 (\\264) 389 (\\001) -230 (que)] TJ").text(), "así que");
    // On a capital it's higher, and the letter's box reaches up over it.
    let capital = read("2.5 Ts [(\\264) 500] TJ 0 Ts (E) Tj");
    assert_eq!(capital.text(), "É");
    let b = capital.chars[0].quad.bbox();
    assert!([b.x0 - 10.0, b.y0 - 88.7, b.x1 - 15.0, b.y1 - 102.2].iter().all(|d| d.abs() < 0.1), "{b:?}");

    // Beside a letter, on two of them, or on the line above, it stands for itself.
    for (ops, text) in [("(20 \\006A \\260C \\264a\\264) Tj", "20 ˚A °C ´a´"), ("[-250 (\\210) 750 (aa)] TJ", "aˆa"), ("(\\250) Tj 0 -12 Td (o) Tj", "¨\no")] {
        assert_eq!(read(ops).text(), text);
    }

    // Lowered cedilla extends the quad downward without splitting the word onto another line,
    // while an overly lowered mark (> 0.4 em) stays separate.
    let lowered = read("(fran) Tj -3.5 Ts [(\\270) 500] TJ 0 Ts (Cais) Tj");
    assert_eq!(lowered.text(), "franÇais");
    let lb = lowered.chars[4].quad.bbox();
    assert!((lb.y1 - 105.7).abs() < 0.1, "{lb:?}");
    assert_eq!(read("-4.8 Ts [(\\270) 500] TJ 0 Ts (C) Tj").text(), "¸\nC");

    // FillStroke (`2 Tr`) on split operators and per-glyph fake-bold twins pair cleanly.
    assert_eq!(read("2 Tr 2.5 Ts [(\\264) 500] TJ 0 Ts (Etat) Tj").text(), "État");
    assert_eq!(read("1 0 0 1 10 100 Tm (\\264) Tj 1 0 0 1 10.2 100 Tm (\\264) Tj 1 0 0 1 10 100 Tm (E) Tj 1 0 0 1 10.2 100 Tm (E) Tj").text(), "É");
    assert_eq!(read("1 0 0 1 10 100 Tm (S) Tj 1 0 0 1 10.2 100 Tm (S) Tj 1 0 0 1 10 100 Tm (\\270) Tj 1 0 0 1 10.2 100 Tm (\\270) Tj").text(), "Ş");

    // Mismatched render mode, opaque fill cover, font size, direction, or zero-advance outside
    // the base box must never merge.
    let inv_doc = Document::from_bytes(page("BT /F1 10 Tf 10 100 Td 3 Tr [(\\264) 500] TJ 0 Tr (e) Tj ET", vec![font.clone()]), None).unwrap();
    let inv_hidden = inv_doc.hidden_text(0).unwrap();
    assert!(inv_hidden.iter().any(|(by, tp)| *by == reader_core::HiddenBy::RenderMode && tp.text() == "´"), "{inv_hidden:?}");

    let cov_doc = Document::from_bytes(
        page("BT /F1 20 Tf 20 150 Td (\\264) Tj ET 1 g 15 140 20 35 re f 0 g BT /F1 20 Tf 20 150 Td (e) Tj ET", vec![font.clone()]),
        None,
    )
    .unwrap();
    let cov_hidden = cov_doc.hidden_text(0).unwrap();
    assert!(cov_hidden.iter().any(|(by, tp)| *by == reader_core::HiddenBy::Fill && tp.text() == "´"), "{cov_hidden:?}");

    assert_ne!(text_page(page("BT /F1 100 Tf 50 150 Td (E) Tj /F1 10 Tf 22.5 -65 Td (`) Tj ET", vec![font.clone()])).text(), "È");
    assert_ne!(
        text_page(page("BT /F1 20 Tf 1 0 0 1 50 100 Tm (e) Tj 0 1 -1 0 50.6 90.6 Tm (\\264) Tj ET", vec![font.clone()])).text(),
        "é"
    );

    // Zero-advance accent outside the base box and narrow-letter off-centre accent stay separate.
    let zero_widths = format!("{}0 {}", "500 ".repeat(179), "500 ".repeat(75));
    let zero_font = obj(&format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /FirstChar 1 /LastChar 255 /Widths [{zero_widths}] /Encoding /WinAnsiEncoding >>"
    ));
    assert_ne!(text_page(page("BT /F1 20 Tf 19 150 Td (\\264) Tj 1 0 Td (e) Tj ET", vec![zero_font])).text(), "é");

    let narrow_widths = "150 ".repeat(255);
    let narrow_font = obj(&format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /FirstChar 1 /LastChar 255 /Widths [{narrow_widths}] /Encoding /WinAnsiEncoding >>"
    ));
    assert_ne!(text_page(page("BT /F1 40 Tf 20 150 Td (e) Tj 3.8 0 Td (\\264) Tj ET", vec![narrow_font])).text(), "é");

    // Skewed/oblique transform expands downward for a lowered accent without shrinking the top edge.
    let skewed = text_page(page("BT /F1 20 Tf 1 0 0.5 1 50 100 Tm (e) Tj 1 0 0.5 1 51.8 99.2 Tm (\\264) Tj ET", vec![font.clone()]));
    assert_eq!(skewed.text(), "é");
    let sb = skewed.chars[0].quad.bbox();
    assert!((sb.y0 - 82.4).abs() < 0.1 && (sb.y1 - 105.2).abs() < 0.1, "{sb:?}");

    // `/ActualText` accent pairs even when no other accent is on the page, and clipped pairs merge.
    let actual_widths = "500 ".repeat(255);
    let actual_font = obj(&format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /FirstChar 1 /LastChar 255 /Widths [{actual_widths}] /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [1 /.notdef] >> >>"
    ));
    let actual_tp = text_page(page("BT /F1 10 Tf 10 100 Td /Span << /ActualText <FEFF00B4> >> BDC [(\\001) 500] TJ EMC (e) Tj ET", vec![actual_font]));
    assert_eq!(actual_tp.text(), "é");

    let clip_doc = Document::from_bytes(page("BT /F1 10 Tf -100 100 Td [(\\264) 500 (e)] TJ ET", vec![font]), None).unwrap();
    let clip_hidden = clip_doc.hidden_text(0).unwrap();
    assert!(clip_hidden.iter().any(|(by, tp)| *by == reader_core::HiddenBy::Clip && tp.text() == "é"), "{clip_hidden:?}");
}
