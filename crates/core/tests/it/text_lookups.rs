//! Lookup invariants and parity for TextPage lines, words, ranges and rectangles, on real PDF
//! pages, OCR text and manually constructed edge cases.

use super::cjk_and_jpx::{obj, pdf, stream};
use reader_core::{Document, OcrLine, OcrPage, OcrWord, Quad, Rect, Size, TextChar, TextLine, TextPage, TextSource, TextWord};
use std::ops::Range;

fn ocr_word(text: &str, x0: f32, y0: f32, x1: f32, y1: f32) -> OcrWord {
    OcrWord { text: text.into(), quad: Quad::from_rect(Rect::new(x0, y0, x1, y1)), confidence: 0.99 }
}

fn text_pdf(content: &str, page_extra: &str) -> Vec<u8> {
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R {page_extra} >>"
        )),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"),
        stream("", content.as_bytes()),
    ];
    pdf(&objs)
}

fn text_page(content: &str) -> std::sync::Arc<TextPage> {
    Document::from_bytes(text_pdf(content, ""), None).unwrap().text_page(0).unwrap()
}

fn reference_line_of(tp: &TextPage, index: usize) -> Option<usize> {
    let i = index.min(tp.chars.len().saturating_sub(1));
    tp.lines.iter().position(|l| l.chars.contains(&i))
}

fn reference_word_of(tp: &TextPage, index: usize) -> Option<&TextWord> {
    tp.words.iter().find(|w| w.chars.contains(&index))
}

fn reference_text_range(tp: &TextPage, range: Range<usize>) -> String {
    let mut s = String::new();
    let (a, b) = (range.start.min(tp.chars.len()), range.end.min(tp.chars.len()));
    if a >= b {
        return s;
    }
    let mut join = false;
    let mut written = false;
    for line in &tp.lines {
        let (la, lb) = (line.chars.start.max(a), line.chars.end.min(b));
        if la >= lb {
            continue;
        }
        if join {
            if s.ends_with('-') {
                s.pop();
            }
        } else if written {
            s.push('\n');
        }
        for c in &tp.chars[la..lb] {
            s.push(c.c);
        }
        written = true;
        join = line.hyphenated && lb == line.chars.end;
    }
    s
}

fn reference_range_rects(tp: &TextPage, range: Range<usize>) -> Vec<Rect> {
    let mut out = Vec::new();
    let (ra, rb) = (range.start.min(tp.chars.len()), range.end.min(tp.chars.len()));
    if ra >= rb {
        return out;
    }
    for line in &tp.lines {
        let (a, b) = (line.chars.start.max(ra), line.chars.end.min(rb));
        if a >= b {
            continue;
        }
        let mut r = Rect::EMPTY;
        for c in &tp.chars[a..b] {
            r = r.union(&c.quad.bbox());
        }
        if !r.is_empty() {
            out.push(r);
        }
    }
    out
}

fn assert_lookup_parity(tp: &TextPage) {
    let n = tp.chars.len();
    for i in (0..=n + 2).chain(std::iter::once(usize::MAX)) {
        assert_eq!(tp.line_of(i), reference_line_of(tp, i), "line_of({i})");
        assert_eq!(tp.word_of(i), reference_word_of(tp, i), "word_of({i})");
    }
    let mut indexes: Vec<usize> = (0..=n + 2).collect();
    indexes.push(usize::MAX);
    for &a in &indexes {
        for &b in &indexes {
            assert_eq!(tp.text_range(a..b), reference_text_range(tp, a..b), "text_range({a}..{b})");
            assert_eq!(tp.range_rects(a..b), reference_range_rects(tp, a..b), "range_rects({a}..{b})");
            let mut out = String::from("prefix-");
            tp.text_range_into(&mut out, a..b);
            assert_eq!(out, format!("prefix-{}", reference_text_range(tp, a..b)), "text_range_into prefix- {a}..{b}");
        }
    }
}

fn assert_partition_and_parity(tp: &TextPage) {
    let n = tp.chars.len();
    for line in &tp.lines {
        assert!(line.chars.start < line.chars.end && line.chars.end <= n, "line {:?} of {n} chars", line.chars);
    }
    if let Some(first) = tp.lines.first() {
        assert_eq!(first.chars.start, 0);
        for pair in tp.lines.windows(2) {
            assert_eq!(pair[0].chars.end, pair[1].chars.start, "lines not contiguous");
        }
        assert_eq!(tp.lines.last().unwrap().chars.end, n);
    } else {
        assert_eq!(n, 0, "chars present without covering lines");
    }
    for word in &tp.words {
        assert!(word.chars.start < word.chars.end && word.chars.end <= n, "word {:?} of {n} chars", word.chars);
    }
    for pair in tp.words.windows(2) {
        assert!(pair[0].chars.end <= pair[1].chars.start, "words overlap: {:?} {:?}", pair[0].chars, pair[1].chars);
    }
    assert_lookup_parity(tp);
}

fn span(start: usize, end: usize) -> Range<usize> {
    start..end
}

fn manual_page(chars: &str, lines: &[(usize, usize, bool)], words: &[(usize, usize)]) -> TextPage {
    let chars: Vec<TextChar> = chars
        .chars()
        .enumerate()
        .map(|(i, c)| {
            let x = i as f32 * 10.0;
            TextChar { c, quad: Quad::from_rect(Rect::new(x, 0.0, x + 8.0, 10.0)), size: 10.0, synthetic: false, style: 0 }
        })
        .collect();
    let lines: Vec<TextLine> = lines
        .iter()
        .enumerate()
        .map(|(i, &(start, end, hyphenated))| {
            let y = -(i as f32) * 20.0;
            TextLine {
                chars: start..end,
                words: i..i,
                bbox: Rect::new(start as f32 * 10.0, y, end as f32 * 10.0, y + 10.0),
                rtl: false,
                hyphenated,
                ocr: false,
            }
        })
        .collect();
    let words: Vec<TextWord> = words
        .iter()
        .map(|&(start, end)| TextWord { chars: start..end, bbox: Rect::new(start as f32 * 10.0, 0.0, end as f32 * 10.0, 10.0) })
        .collect();
    TextPage { page: 0, size: Size::new(300.0, 300.0), chars, words, lines, source: TextSource::Pdf, styles: Vec::new() }
}

#[test]
fn page_partitions_have_exact_lookup_parity() {
    let empty = TextPage::empty(0, Size::new(200.0, 300.0));
    assert_partition_and_parity(&empty);
    assert_eq!(empty.line_of(0), None);
    assert_eq!(empty.word_of(0), None);

    let single = text_page("BT /F1 12 Tf 20 200 Td (A) Tj ET");
    assert_eq!(single.chars.len(), 1);
    assert_partition_and_parity(&single);

    let hyphenated = text_page(
        "BT /F1 12 Tf 20 260 Td (hy-) Tj ET\n\
         BT /F1 12 Tf 20 240 Td (-) Tj ET\n\
         BT /F1 12 Tf 20 220 Td (phen) Tj ET",
    );
    assert!(hyphenated.lines.len() >= 3, "{hyphenated:?}");
    assert!(hyphenated.lines.iter().any(|l| hyphenated.text_range(l.chars.clone()) == "-"), "{hyphenated:?}");
    assert_partition_and_parity(&hyphenated);

    let columns = text_page(
        "BT /F1 12 Tf 20 260 Td (Left top) Tj ET\n\
         BT /F1 12 Tf 20 240 Td (Left bottom) Tj ET\n\
         BT /F1 12 Tf 180 260 Td (Right top) Tj ET\n\
         BT /F1 12 Tf 180 240 Td (Right bottom) Tj ET",
    );
    assert_partition_and_parity(&columns);

    let rotated_doc = Document::from_bytes(
        text_pdf("BT /F1 12 Tf 20 200 Td (Rotated one) Tj ET\nBT /F1 12 Tf 20 180 Td (Rotated two) Tj ET", "/Rotate 90"),
        None,
    )
    .unwrap();
    assert_partition_and_parity(&rotated_doc.text_page(0).unwrap());
}

#[test]
fn rtl_and_ocr_partitions_have_exact_lookup_parity() {
    let rtl = TextPage::from_ocr(
        0,
        Size::new(300.0, 400.0),
        &OcrPage {
            lines: vec![
                OcrLine {
                    words: vec![ocr_word("مرحبا", 200.0, 60.0, 260.0, 75.0), ocr_word("بالعالم", 120.0, 60.0, 190.0, 75.0)],
                    rtl: true,
                    ..Default::default()
                },
                OcrLine {
                    words: vec![ocr_word("שלום", 200.0, 100.0, 250.0, 115.0), ocr_word("עולם", 140.0, 100.0, 190.0, 115.0)],
                    rtl: true,
                    ..Default::default()
                },
            ],
            engine: "test".into(),
            ..Default::default()
        },
    );
    assert_eq!(rtl.text(), "مرحبا بالعالم\nשלום עולם");
    assert!(rtl.lines.iter().all(|l| l.rtl));
    assert_partition_and_parity(&rtl);

    let cjk = TextPage::from_ocr(
        0,
        Size::new(300.0, 400.0),
        &OcrPage {
            lines: vec![
                OcrLine {
                    words: vec![ocr_word("東京", 60.0, 60.0, 100.0, 75.0), ocr_word("都", 100.0, 60.0, 120.0, 75.0)],
                    block: 0,
                    ..Default::default()
                },
                OcrLine {
                    words: vec![ocr_word("東京", 60.0, 90.0, 100.0, 105.0), ocr_word("2026", 105.0, 90.0, 145.0, 105.0)],
                    block: 0,
                    ..Default::default()
                },
            ],
            engine: "test".into(),
            ..Default::default()
        },
    );
    assert_eq!(cjk.text(), "東京都\n東京 2026");
    assert_eq!(cjk.words[0].chars.end, cjk.words[1].chars.start);
    assert_partition_and_parity(&cjk);

    let native = text_page("BT /F1 12 Tf 20 210 Td (Native line) Tj ET");
    let merged = native.with_ocr(&OcrPage {
        lines: vec![OcrLine { words: vec![ocr_word("Scan", 20.0, 60.0, 70.0, 75.0)], block: 0, ..Default::default() }],
        engine: "test".into(),
        ..Default::default()
    });
    assert_eq!(merged.source, TextSource::Mixed);
    let mut merged_lines: Vec<String> = merged.lines.iter().map(|l| merged.text_range(l.chars.clone())).collect();
    merged_lines.sort();
    assert_eq!(merged_lines, ["Native line", "Scan"]);
    assert_partition_and_parity(&merged);
}

#[test]
fn text_range_into_appends_and_reuses_buffers() {
    let hyphenated = manual_page("-a-", &[(0, 3, true)], &[(0, 3)]);
    let mut out = String::from("prefix-");
    hyphenated.text_range_into(&mut out, 0..3);
    assert_eq!(out, "prefix--a-");

    let starts_hyphen = manual_page("-ab", &[(0, 3, false)], &[(0, 3)]);
    let mut out = String::from("prefix-");
    starts_hyphen.text_range_into(&mut out, 0..3);
    assert_eq!(out, "prefix--ab");

    let page = manual_page("keephy--phentail", &[(0, 4, false), (4, 7, true), (7, 8, true), (8, 12, false), (12, 16, false)], &[(0, 4), (4, 8), (8, 16)]);
    assert_eq!(page.text(), "keep\nhyphen\ntail");

    let mut buf = String::new();
    for range in [span(0, 4), span(4, 7), span(4, 8), span(0, 12), span(0, 16), span(3, 13), span(4, 4), span(5, 2), span(16, 21)] {
        buf.clear();
        page.text_range_into(&mut buf, range.clone());
        assert_eq!(buf, page.text_range(range.clone()), "buffer reuse for {range:?}");
    }

    for range in [span(2, 2), span(5, 2), span(16, 21)] {
        let mut untouched = String::from("untouched");
        page.text_range_into(&mut untouched, range.clone());
        assert_eq!(untouched, "untouched", "range {range:?} changed the buffer");
    }

    let partial = manual_page("keephy-phenend", &[(0, 4, false), (4, 11, true), (11, 14, false)], &[(0, 10)]);
    assert_eq!(partial.text_range(0..7), "keep\nhy-");
    assert_eq!(partial.text_range(0..4), "keep");
    assert_eq!(partial.text_range(4..7), "hy-");
}

#[test]
fn manual_page_with_gaps_and_empty_ranges_has_lookup_parity() {
    let tp = manual_page(
        "abcdefghij",
        &[(0, 0, false), (0, 2, false), (2, 2, false), (4, 7, false), (7, 7, false), (8, 10, false)],
        &[(0, 0), (0, 2), (2, 2), (3, 5), (5, 5), (5, 9)],
    );
    assert_lookup_parity(&tp);
    assert_eq!(tp.line_of(0), Some(1));
    assert_eq!(tp.line_of(2), None);
    assert_eq!(tp.word_of(2), None);
    assert_eq!(tp.range_rects(2..4), Vec::<Rect>::new());

    let overlong = manual_page("abcdef", &[(0, 4, false), (5, 10, false)], &[(0, 4), (5, 6)]);
    assert_lookup_parity(&overlong);
    let rects = overlong.range_rects(0..10);
    assert_eq!(rects, reference_range_rects(&overlong, 0..10));
    assert_eq!(overlong.range_rects(0..6), rects);
    assert_eq!(rects.len(), 2);
    assert_eq!(overlong.range_rects(5..100), vec![overlong.chars[5].quad.bbox()]);
}
