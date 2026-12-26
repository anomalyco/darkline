//! Arabic RTL text extraction, unmapped `/ToUnicode` fallback, and diacritic-insensitive search
//! (#863): mixed RTL/LTR run order on one line, subset TrueType and Type 0 fonts whose
//! `/ToUnicode` omits a glyph at code `0x4B` (tanween fatha `U+064B`), and Arabic harakat search
//! with exact highlight spans.

use super::cjk_and_jpx::{fields, obj, pdf, stream};
use reader_core::{CancelToken, Document, FindEvent, FindRequest, Query, SearchHit, SearchOptions, TextPage};
use std::fmt::Write as _;
use std::sync::Arc;

fn find_via_doc(doc: &Document, query: &str, opts: SearchOptions) -> Vec<SearchHit> {
    let q = Query::new(query, opts).unwrap();
    let req = FindRequest::new(q);
    let mut hits = Vec::new();
    doc.find(&req, &CancelToken::new(), |ev| {
        if let FindEvent::Page(pm) = ev {
            hits.extend(doc.resolve_matches(pm.page, &pm.matches).unwrap());
        }
        true
    })
    .unwrap();
    hits
}

/// Build a one-page PDF with an Identity-H Type 0 Unicode font (fixed width 600) and custom
/// content stream `content`.
fn unicode_page_pdf(content: &str) -> Vec<u8> {
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>"),
        obj("<< /Type /Font /Subtype /Type0 /BaseFont /TestArabic /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode /Identity-H >>"),
        obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /DW 600 >>"),
        obj("<< /Type /FontDescriptor /FontName /TestArabic /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 >>"),
        stream("", content.as_bytes()),
    ];
    pdf(&objs)
}

fn hex_utf16(s: &str) -> String {
    let mut out = String::new();
    for u in s.encode_utf16() {
        let _ = write!(out, "{u:04X}");
    }
    out
}

/// Draw a sequence of `(x, y, visual_ltr_text)` pieces on a single page.
fn draw_pieces(pieces: &[(f32, f32, &str)]) -> Arc<TextPage> {
    let mut content = String::new();
    for &(x, y, text) in pieces {
        let _ = writeln!(content, "BT /F1 12 Tf 1 0 0 1 {x} {y} Tm <{}> Tj ET", hex_utf16(text));
    }
    Document::from_bytes(unicode_page_pdf(&content), None).unwrap().text_page(0).unwrap()
}

/// Build a minimal TrueType font with `num_glyphs` empty glyphs, optional `cmap` subtables
/// (Mac Roman `(1, 0)` format 0, Windows Symbol `(3, 0)` format 4, Windows Unicode `(3, 1)`
/// format 4), and optional `post` format 2.0 glyph names (or format 3.0 when `post_names` is None).
fn build_subset_ttf(
    num_glyphs: u16,
    mac_roman: Option<&[(u8, u8)]>,
    win_symbol: Option<&[(u16, u16)]>,
    win_unicode: Option<&[(u16, u16)]>,
    post_names: Option<&[(u16, &str)]>,
) -> Vec<u8> {
    let n = u32::from(num_glyphs);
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

    tables.push((b"hmtx", (0..n).flat_map(|_| [0x02, 0x58, 0, 0]).collect()));
    tables.push((b"loca", vec![0; (n as usize + 1) * 2]));
    tables.push((b"glyf", Vec::new()));

    // Build `cmap` table with requested subtables.
    let mut subtables: Vec<(u16, u16, Vec<u8>)> = Vec::new();
    if let Some(map) = mac_roman {
        let mut sub = Vec::with_capacity(262);
        fields(&mut sub, &[0, 262, 0], &[2, 2, 2]);
        let mut ids = [0u8; 256];
        for &(code, gid) in map {
            ids[code as usize] = gid;
        }
        sub.extend_from_slice(&ids);
        subtables.push((1, 0, sub));
    }
    let build_format4 = |entries: &[(u16, u16)]| -> Vec<u8> {
        let mut sorted: Vec<(u16, u16)> = entries.to_vec();
        sorted.sort_by_key(|&(c, _)| c);
        let seg_count = sorted.len() + 1; // + sentinel 0xFFFF
        let seg_count_x2 = (seg_count * 2) as u16;
        let len = 14 + seg_count * 8 + 2;
        let mut sub = Vec::with_capacity(len);
        fields(&mut sub, &[4, len as u32, 0, u32::from(seg_count_x2), 2, 0, 0], &[2, 2, 2, 2, 2, 2, 2]);
        for &(c, _) in &sorted {
            fields(&mut sub, &[u32::from(c)], &[2]);
        }
        fields(&mut sub, &[0xFFFF, 0], &[2, 2]); // endCode sentinel + reservedPad
        for &(c, _) in &sorted {
            fields(&mut sub, &[u32::from(c)], &[2]);
        }
        fields(&mut sub, &[0xFFFF], &[2]); // startCode sentinel
        for &(c, g) in &sorted {
            let delta = g.wrapping_sub(c);
            fields(&mut sub, &[u32::from(delta)], &[2]);
        }
        fields(&mut sub, &[1], &[2]); // idDelta sentinel
        for _ in 0..seg_count {
            fields(&mut sub, &[0], &[2]); // idRangeOffset
        }
        sub
    };
    if let Some(map) = win_symbol {
        subtables.push((3, 0, build_format4(map)));
    }
    if let Some(map) = win_unicode {
        subtables.push((3, 1, build_format4(map)));
    }
    if !subtables.is_empty() {
        subtables.sort_by_key(|&(p, e, _)| (p, e));
        let mut cmap = Vec::new();
        fields(&mut cmap, &[0, subtables.len() as u32], &[2, 2]);
        let mut off = 4 + 8 * subtables.len();
        for &(p, e, ref sub) in &subtables {
            fields(&mut cmap, &[u32::from(p), u32::from(e), off as u32], &[2, 2, 4]);
            off += sub.len();
        }
        for (_, _, sub) in subtables {
            cmap.extend_from_slice(&sub);
        }
        tables.push((b"cmap", cmap));
    }

    // Build `post` table: version 2.0 when names are supplied, version 3.0 otherwise.
    let mut post = Vec::new();
    if let Some(names) = post_names {
        fields(&mut post, &[0x0002_0000, 0, 0, 0, 0, 0, 0, 0, 0], &[4, 4, 2, 2, 4, 4, 4, 4, 4]);
        fields(&mut post, &[n], &[2]);
        let mut name_indices = vec![0u16; num_glyphs as usize];
        let mut extra_strings: Vec<&str> = Vec::new();
        for &(gid, name) in names {
            if usize::from(gid) < name_indices.len() {
                name_indices[usize::from(gid)] = 258 + extra_strings.len() as u16;
                extra_strings.push(name);
            }
        }
        for idx in name_indices {
            fields(&mut post, &[u32::from(idx)], &[2]);
        }
        for name in extra_strings {
            post.push(name.len() as u8);
            post.extend_from_slice(name.as_bytes());
        }
    } else {
        fields(&mut post, &[0x0003_0000, 0, 0, 0, 0, 0, 0, 0, 0], &[4, 4, 2, 2, 4, 4, 4, 4, 4]);
    }
    tables.push((b"post", post));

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

fn to_unicode_1byte(entries: &[(u8, char)]) -> Vec<u8> {
    let chars: String = entries.iter().map(|(code, c)| format!("<{code:02X}> <{:04X}>\n", *c as u32)).collect();
    let body = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Subset-UCS def /CMapType 2 def\n\
         1 begincodespacerange <00> <FF> endcodespacerange\n\
         {} beginbfchar\n{chars}endbfchar\n\
         endcmap CMapName currentdict /CMap defineresource pop end end",
        entries.len()
    );
    stream("", body.as_bytes())
}

fn to_unicode_2byte(entries: &[(u16, char)]) -> Vec<u8> {
    let chars: String = entries.iter().map(|(code, c)| format!("<{code:04X}> <{:04X}>\n", *c as u32)).collect();
    let body = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Subset-UCS def /CMapType 2 def\n\
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
         {} beginbfchar\n{chars}endbfchar\n\
         endcmap CMapName currentdict /CMap defineresource pop end end",
        entries.len()
    );
    stream("", body.as_bytes())
}

/// Bug 1 (#863): Mixed RTL/LTR line emitted in right-to-left visual run order (as LibreOffice
/// does for Noto Naskh Arabic + Latin/digits) must stay on one line with `Python 3.12` in order.
#[test]
fn arabic_mixed_rtl_ltr_runs_stay_on_one_line_in_logical_order() {
    // Visual left-to-right layout on y = 200 (each glyph is 7.2pt wide at 12pt / DW 600):
    //   [تثبّت] [مشروع] [في] [transformers] [مكتبة] [مع] [Python] [3.12] [استخدمنا]
    // Emitted in right-to-left run order: استخدمنا -> 3.12 -> Python -> مع مكتبة -> transformers -> في مشروع تثبّت
    // Visual Arabic strings are reversed left-to-right in glyph order.
    let vis = |s: &str| -> String { s.chars().rev().collect() };
    let w_istakhdamna = vis("استخدمنا"); // 8 chars = 57.6pt
    let w_maa = vis("مع"); // 2 chars = 14.4pt
    let w_maktaba = vis("مكتبة"); // 5 chars = 36.0pt
    let w_fi = vis("في"); // 2 chars = 14.4pt
    let w_mashru = vis("مشروع"); // 5 chars = 36.0pt
    let w_tathabbat = vis("تثبّت"); // 5 chars = 36.0pt

    let tp = draw_pieces(&[
        (450.0, 200.0, &w_istakhdamna),
        (417.0, 200.0, "3.12"),          // 28.8pt -> ends at 445.8, gap 4.2pt left of 450
        (370.0, 200.0, "Python"),        // 43.2pt -> ends at 413.2, gap 3.8pt left of 417
        (351.0, 200.0, &w_maa),          // 14.4pt -> ends at 365.4
        (311.0, 200.0, &w_maktaba),      // 36.0pt -> ends at 347.0
        (220.0, 200.0, "transformers"),  // 86.4pt -> ends at 306.4
        (201.0, 200.0, &w_fi),           // 14.4pt -> ends at 215.4
        (161.0, 200.0, &w_mashru),       // 36.0pt -> ends at 197.0
        (121.0, 200.0, &w_tathabbat),    // 36.0pt -> ends at 157.0
    ]);

    assert_eq!(tp.lines.len(), 1, "expected 1 line, got {:?}: {:?}", tp.lines.len(), tp.text());
    assert_eq!(
        tp.text(),
        "استخدمنا Python 3.12 مع مكتبة transformers في مشروع تثبّت"
    );

    // Line starting with a multi-piece LTR run at the right margin (`Python 3.12 في مشروع`).
    let tp_start = draw_pieces(&[
        (420.0, 200.0, "3.12"),
        (373.0, 200.0, "Python"),
        (354.0, 200.0, &w_fi),
        (314.0, 200.0, &w_mashru),
    ]);
    assert_eq!(tp_start.lines.len(), 1, "got {:?}", tp_start.text());
    assert_eq!(tp_start.text(), "Python 3.12 في مشروع");

    // Line with three consecutive non-RTL pieces (`Visual Studio 1.9`) inside an Arabic sentence.
    let tp_multi = draw_pieces(&[
        (450.0, 200.0, &w_istakhdamna),
        (424.0, 200.0, "1.9"),
        (377.0, 200.0, "Studio"),
        (330.0, 200.0, "Visual"),
        (311.0, 200.0, &w_maa),
        (271.0, 200.0, &w_maktaba),
    ]);
    assert_eq!(tp_multi.lines.len(), 1, "got {:?}", tp_multi.text());
    assert_eq!(tp_multi.text(), "استخدمنا Visual Studio 1.9 مع مكتبة");

    // Pure-LTR URL beside a list marker drawn right-to-left on an Arabic page must stay separate.
    let tp_marker = draw_pieces(&[
        (400.0, 250.0, &vis("المراجع العربية")),
        (200.0, 200.0, ".2"),
        (58.0, 200.0, "https://example.com"),
    ]);
    assert!(
        !tp_marker.text().contains("https://example.com .2"),
        "list marker falsely merged onto URL: {:?}",
        tp_marker.text()
    );
}

/// Bug 2 (#863): Symbolic embedded TrueType subset font with `/ToUnicode` omitting code `0x4B`
/// (tanween fatha `U+064B`) recovers `U+064B` from the font's `post` v2.0 glyph name (`uni064B`)
/// or Unicode `cmap`, and NEVER leaks ASCII `'K'` (`0x4B`) when unmapped.
#[test]
fn unmapped_tounicode_code_0x4b_recovers_tanween_and_never_leaks_k() {
    // Word: جنيهًا (visual L->R: ا  ً  ه  ي  ن  ج).
    // Assign subset codes: 0x01=ج, 0x02=ن, 0x03=ي, 0x04=ه, 0x4B=ً (U+064B), 0x05=ا.
    // ToUnicode omits 0x4B!
    let mac_map: &[(u8, u8)] = &[(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (0x4B, 0x4B)];
    let to_uni_1 = to_unicode_1byte(&[
        (1, 'ج'),
        (2, 'ن'),
        (3, 'ي'),
        (4, 'ه'),
        (5, 'ا'),
    ]);

    let make_simple_tt_pdf = |font_bytes: Vec<u8>, to_uni: Vec<u8>| -> Vec<u8> {
        let mut widths = vec!["600"; 0x4C];
        widths[0x4B] = "0"; // combining mark tanween fatha has zero width
        let widths_str = widths.join(" ");
        let objs = vec![
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 8 0 R >>"),
            obj(&format!(
                "<< /Type /Font /Subtype /TrueType /BaseFont /BAAAAA+NotoNaskhArabic /FirstChar 0 /LastChar 75 /Widths [{widths_str}] /FontDescriptor 5 0 R /ToUnicode 7 0 R >>"
            )),
            obj("<< /Type /FontDescriptor /FontName /BAAAAA+NotoNaskhArabic /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 6 0 R >>"),
            stream(&format!("/Length1 {}", font_bytes.len()), &font_bytes),
            to_uni,
            // Visual L->R: ا (05), ً (4B), ه (04), ي (03), ن (02), ج (01).
            stream("", b"BT /F1 12 Tf 1 0 0 1 100 100 Tm <054B04030201> Tj ET"),
        ];
        pdf(&objs)
    };

    // Case 2A: Symbolic simple TrueType with `post` v2.0 naming GID 0x4B = "uni064B".
    let ttf_post = build_subset_ttf(80, Some(mac_map), None, None, Some(&[(0x4B, "uni064B")]));
    let tp_post = Document::from_bytes(make_simple_tt_pdf(ttf_post, to_uni_1.clone()), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    let text_post = tp_post.text();
    assert!(!text_post.contains('K'), "leaked raw 'K': {text_post:?}");
    assert!(text_post.contains('\u{064B}'), "failed to recover U+064B from post v2.0: {text_post:?}");
    assert_eq!(text_post, "جنيهًا");

    // Case 2B: Symbolic simple TrueType with NO Unicode cmap and `post` v3.0 (no glyph names).
    // Must NEVER leak ASCII 'K'.
    let ttf_unmapped = build_subset_ttf(80, Some(mac_map), None, None, None);
    let tp_unmapped = Document::from_bytes(make_simple_tt_pdf(ttf_unmapped, to_uni_1), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    let text_unmapped = tp_unmapped.text();
    assert!(!text_unmapped.contains('K'), "leaked raw 'K' for unmapped glyph: {text_unmapped:?}");
    assert_eq!(text_unmapped, "جنيها");

    // Case 2C & 2D & 2E: Embedded Type0 (CIDFontType2) subset font where `/ToUnicode` omits 0x004B.
    let to_uni_2 = to_unicode_2byte(&[
        (1, 'ج'),
        (2, 'ن'),
        (3, 'ي'),
        (4, 'ه'),
        (5, 'ا'),
    ]);
    let make_type0_pdf = |font_bytes: Vec<u8>, to_uni: Vec<u8>| -> Vec<u8> {
        let objs = vec![
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 9 0 R >>"),
            obj("<< /Type /Font /Subtype /Type0 /BaseFont /BAAAAA+NotoNaskhArabic /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 8 0 R >>"),
            obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /BAAAAA+NotoNaskhArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 600 /W [75 [0]] /FontDescriptor 6 0 R >>"),
            obj("<< /Type /FontDescriptor /FontName /BAAAAA+NotoNaskhArabic /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>"),
            stream(&format!("/Length1 {}", font_bytes.len()), &font_bytes),
            to_uni,
            stream("", b"BT /F1 12 Tf 1 0 0 1 100 100 Tm <0005004B0004000300020001> Tj ET"),
        ];
        pdf(&objs)
    };

    // Case 2C: Type0 with dummy Mac Roman (1,0) cmap + post v2.0 ("uni064B") -> must recover U+064B, NOT 'K'!
    let t0_post = build_subset_ttf(80, Some(mac_map), None, None, Some(&[(0x4B, "uni064B")]));
    let tp_t0_post = Document::from_bytes(make_type0_pdf(t0_post, to_uni_2.clone()), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    assert!(!tp_t0_post.text().contains('K'), "Type0 leaked 'K': {:?}", tp_t0_post.text());
    assert_eq!(tp_t0_post.text(), "جنيهًا");

    // Case 2D: Type0 with dummy Mac Roman (1,0) cmap + post v3.0 (no names, no Unicode cmap) -> must NOT leak 'K'!
    let t0_mac_only = build_subset_ttf(80, Some(mac_map), None, None, None);
    let tp_t0_mac = Document::from_bytes(make_type0_pdf(t0_mac_only, to_uni_2.clone()), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    assert!(!tp_t0_mac.text().contains('K'), "Type0 MacRoman cmap leaked 'K': {:?}", tp_t0_mac.text());
    assert_eq!(tp_t0_mac.text(), "جنيها");

    // Case 2E: Type0 with BOTH Windows Symbol (3,0) mapping 0x4B->0x4B AND Windows Unicode (3,1) mapping U+064B->0x4B.
    let t0_sym_and_uni = build_subset_ttf(80, None, Some(&[(0x4B, 0x4B)]), Some(&[(0x064B, 0x4B)]), None);
    let tp_t0_uni = Document::from_bytes(make_type0_pdf(t0_sym_and_uni, to_uni_2), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    assert!(!tp_t0_uni.text().contains('K'), "Type0 Symbol cmap shadowed Unicode cmap: {:?}", tp_t0_uni.text());
    assert_eq!(tp_t0_uni.text(), "جنيهًا");

    // Case 2F: Embedded TrueType with omitted /Flags, explicit /Encoding /WinAnsiEncoding,
    // only a (1,0) Mac Roman cmap, and post v3.0 still extracts via its explicit /Encoding.
    let ttf_winansi = build_subset_ttf(128, Some(&[(0x48, 1), (0x69, 2)]), None, None, None);
    let winansi_pdf = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>"),
        obj("<< /Type /Font /Subtype /TrueType /BaseFont /WinAnsiTest /FirstChar 0 /LastChar 127 /Encoding /WinAnsiEncoding /FontDescriptor 5 0 R >>"),
        obj("<< /Type /FontDescriptor /FontName /WinAnsiTest /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 6 0 R >>"),
        stream(&format!("/Length1 {}", ttf_winansi.len()), &ttf_winansi),
        stream("", b"BT /F1 12 Tf 1 0 0 1 20 100 Tm <4869> Tj ET"),
    ]);
    assert_eq!(Document::from_bytes(winansi_pdf, None).unwrap().text_page(0).unwrap().text(), "Hi");

    // Case 2G: A malicious Format 13 cmap subtable spanning 0..=u32::MAX must be skipped
    // (bounded work, no DoS) and must not shadow a genuine (3,1) Unicode cmap.
    let mut ttf_f13 = build_subset_ttf(80, None, None, Some(&[(0x064B, 0x4B)]), None);
    // Append a (0, 6) Format 13 subtable covering 0..=u32::MAX -> gid 1 alongside the (3, 1) subtable.
    // Rebuild cleanly with both (0, 6) Format 13 and (3, 1) Format 4.
    let mut f13_sub = Vec::new();
    fields(&mut f13_sub, &[13, 0, 28, 0, 1, 0, u32::MAX, 1], &[2, 2, 4, 4, 4, 4, 4, 4]);
    let mut f4_sub = Vec::new();
    fields(&mut f4_sub, &[4, 32, 0, 4, 2, 0, 0, 0x064B, 0xFFFF, 0, 0x064B, 0xFFFF, 0x004Bu16.wrapping_sub(0x064B) as u32, 1, 0, 0], &[2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    let mut cmap_f13 = Vec::new();
    fields(&mut cmap_f13, &[0, 2, 0, 6, 20, 3, 1, 20 + f13_sub.len() as u32], &[2, 2, 2, 2, 4, 2, 2, 4]);
    cmap_f13.extend_from_slice(&f13_sub);
    cmap_f13.extend_from_slice(&f4_sub);
    // Patch the cmap table in a fresh font with the combined (0, 6) Format 13 + (3, 1) Format 4 cmap.
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    fields(&mut head, &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0], &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    fields(&mut hhea, &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 80], &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    fields(&mut maxp, &[0x10000, 80], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..80).flat_map(|_| [0x02, 0x58, 0, 0]).collect()));
    tables.push((b"loca", vec![0; 81 * 2]));
    tables.push((b"glyf", Vec::new()));
    tables.push((b"cmap", cmap_f13));
    tables.sort_by_key(|t| *t.0);
    ttf_f13.clear();
    fields(&mut ttf_f13, &[0x10000, tables.len() as u32, 0, 0, 0], &[4, 2, 2, 2, 2]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        ttf_f13.extend_from_slice(*tag);
        fields(&mut ttf_f13, &[0, offset as u32, data.len() as u32], &[4, 4, 4]);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        ttf_f13.extend_from_slice(data);
        ttf_f13.resize(ttf_f13.len().next_multiple_of(4), 0);
    }
    let to_uni_f13 = to_unicode_2byte(&[(1, 'ج'), (2, 'ن'), (3, 'ي'), (4, 'ه'), (5, 'ا')]);
    let tp_f13 = Document::from_bytes(make_type0_pdf(ttf_f13, to_uni_f13), None)
        .unwrap()
        .text_page(0)
        .unwrap();
    assert_eq!(tp_f13.text(), "جنيهًا");
}

/// Bug 3 (#863): Arabic search ignores harakat/diacritics by default while keeping accurate
/// highlight spans/rects covering trailing diacritics, and keeping Latin diacritic sensitivity.
#[test]
fn arabic_search_ignores_harakat_with_exact_highlight_spans() {
    let vis = |s: &str| -> String { s.chars().rev().collect() };
    let line1 = vis("قالت جدّتي إنّ الكتابَ على الطاولةِ");
    let line2 = vis("ألف جنيهًا وخمسون قرشًا وجنيها وسال");
    let content = format!(
        "BT /F1 12 Tf 1 0 0 1 50 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 50 180 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 50 140 Tm <{}> Tj ET\n",
        hex_utf16(&line1),
        hex_utf16(&line2),
        hex_utf16("café a-b"),
    );
    let doc = Document::from_bytes(unicode_page_pdf(&content), None).unwrap();
    let tp = doc.text_page(0).unwrap();
    let def = SearchOptions::default();
    let whole = SearchOptions { whole_word: true, ..Default::default() };
    let re = SearchOptions { regex: true, ..Default::default() };
    let nodiac = SearchOptions { ignore_diacritics: true, ..Default::default() };

    // Searching unvowelled `الكتاب` matches vowelled `الكتابَ` and highlights the trailing fatha too.
    let direct = tp.find("الكتاب", def);
    let indexed = find_via_doc(&doc, "الكتاب", def);
    assert_eq!(direct.len(), 1, "direct search for الكتاب missed in {:?}", tp.text());
    assert_eq!(indexed.len(), 1, "indexed search for الكتاب missed");
    assert_eq!(direct[0].start, indexed[0].start);
    assert_eq!(direct[0].end, indexed[0].end);
    assert_eq!(tp.text_range(direct[0].start..direct[0].end), "الكتابَ");
    assert_eq!(direct[0].rects.len(), 1);
    assert!(!direct[0].rects[0].is_empty());

    // Whole-word search for `الكتاب` matches `الكتابَ`.
    let wh = tp.find("الكتاب", whole);
    assert_eq!(wh.len(), 1);
    assert_eq!(tp.text_range(wh[0].start..wh[0].end), "الكتابَ");

    // Searching vowelled `جنيهًا` matches BOTH `جنيهًا` and `جنيها` (and unvowelled `جنيها` too).
    assert_eq!(tp.find("جنيهًا", def).len(), 2);
    assert_eq!(tp.find("جنيها", def).len(), 2);
    assert_eq!(find_via_doc(&doc, "جنيهًا", def).len(), 2);

    // Shadda (`جدّتي`), fathatan (`قرشًا`), and kasra (`الطاولةِ`).
    let shadda = tp.find("جدتي", def);
    assert_eq!(shadda.len(), 1);
    assert_eq!(tp.text_range(shadda[0].start..shadda[0].end), "جدّتي");
    let qirsh = tp.find("قرشا", def);
    assert_eq!(qirsh.len(), 1);
    assert_eq!(tp.text_range(qirsh[0].start..qirsh[0].end), "قرشًا");

    // Regex search over vowelled Arabic, and explicit Arabic-diacritic regex stays intact.
    assert_eq!(tp.find("الكتاب.*الطاولة", re).len(), 1);
    assert!(!tp.find("[\u{064B}-\u{0652}]", re).is_empty());
    assert!(tp.find("a[\u{064B}-\u{0652}]b", re).is_empty());

    // Hamza/madda letters stay distinct by default (`سأل` must not match `سال`), while
    // `ignore_diacritics: true` folds them.
    assert!(tp.find("سأل", def).is_empty());
    assert_eq!(tp.find("سأل", nodiac).len(), 1);
    assert_eq!(tp.find("ألف", def).len(), 1);

    // Narrowing soundness through TextIndex: `الكتا` -> `الكتاب` -> `الكتابَ`.
    for q in ["الكتا", "الكتاب", "الكتابَ"] {
        assert_eq!(find_via_doc(&doc, q, def).len(), 1, "narrowing query {q:?} failed");
    }

    // Latin diacritics stay sensitive by default on the same page, and match with ignore_diacritics.
    assert!(tp.find("cafe", def).is_empty());
    assert!(find_via_doc(&doc, "cafe", def).is_empty());
    assert_eq!(tp.find("café", def).len(), 1);
    assert_eq!(tp.find("cafe", nodiac).len(), 1);
}