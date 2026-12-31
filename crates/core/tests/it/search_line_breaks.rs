//! Search across line breaks (#782): hyphenated compounds, hyphens before capitals or digits,
//! full-width CJK punctuation, quotes/dashes/ellipses next to CJK, Korean Hangul, and spaceless
//! Southeast Asian / Tibetan scripts.

use super::cjk_and_jpx::{obj, pdf, stream};
use reader_core::{
    Backend, Bitmap, CancelToken, DocInfo, Document, Error, ErrorKind, FindEvent, FindRequest, OutlineItem, PageContent, Point, Quad, Query, Rasterizer, RawGlyph, RenderRequest, Result, SearchHit, SearchOptions, Size, Transform,
};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

/// Build a single-page PDF containing `lines` (one per visual line) using a Type 0 Identity-H
/// font with `/ToUnicode /Identity-H` and fixed glyph width so any BMP Unicode script extracts
/// with clean per-character quads and line breaks.
fn unicode_lines_pdf(lines: &[&str]) -> Vec<u8> {
    let mut content = String::new();
    let page_h = (lines.len() * 18 + 80).max(200);
    for (i, line) in lines.iter().enumerate() {
        let y = page_h - 40 - i * 18;
        let _ = write!(content, "BT /F1 12 Tf 1 0 0 1 20 {y} Tm <");
        for u in line.encode_utf16() {
            let _ = write!(content, "{u:04X}");
        }
        content.push_str("> Tj ET\n");
    }
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 {page_h}] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>"
        )),
        obj("<< /Type /Font /Subtype /Type0 /BaseFont /TestUnicode /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode /Identity-H >>"),
        obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestUnicode /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /DW 600 >>"),
        obj("<< /Type /FontDescriptor /FontName /TestUnicode /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 >>"),
        stream("", content.as_bytes()),
    ];
    pdf(&objs)
}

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

#[test]
fn search_finds_all_six_line_break_cases_with_multiline_rects() {
    let doc = Document::from_bytes(
        unicode_lines_pdf(&[
            "We use self-",
            "attention with GPT-",
            "4 here.",
            "其余的时候，",
            "大概也只是在那儿。",
            "他说“好”",
            "然后走了。",
            "많은 프로젝트 덕분",
            "에 만들 수 있었습니다.",
            "ห้องสมุดนี้เก็บบทความวิจัยไว้",
            "ในโฟลเดอร์ธรรมดา",
        ]),
        None,
    )
    .unwrap();
    let tp = doc.text_page(0).unwrap();
    let def = SearchOptions::default();

    for (query, expect_rects) in [
        ("self-attention", 2),
        ("selfattention", 2),
        ("GPT-4", 2),
        ("其余的时候，大概", 2),
        ("其余的时候， 大概", 2),
        ("\"好\"然后", 2),
        ("“好”然后", 2),
        ("\"好\" 然后", 2),
        ("덕분에", 2),
        ("덕분 에", 2),
        ("วิจัยไว้ในโฟลเดอร์", 2),
    ] {
        let direct = tp.find(query, def);
        let indexed = find_via_doc(&doc, query, def);
        assert_eq!(direct.len(), 1, "direct search for {query:?} missed");
        assert_eq!(indexed.len(), 1, "indexed search for {query:?} missed");
        assert_eq!(direct[0].start, indexed[0].start, "caret start mismatch for {query:?}");
        assert_eq!(direct[0].end, indexed[0].end, "caret end mismatch for {query:?}");
        assert!(direct[0].start < direct[0].end, "empty caret range for {query:?}");
        assert_eq!(
            direct[0].rects.len(),
            expect_rects,
            "expected {expect_rects} highlight rects for {query:?}, got {:?}",
            direct[0].rects
        );
    }

    // GPT- / 4 joins without a space, so "GPT- 4" must not match.
    assert!(tp.find("GPT- 4", def).is_empty());

    // Highlight for "덕분에" must end at '에', not bleed into the following space before "만들".
    let kr_hit = &tp.find("덕분에", def)[0];
    assert_eq!(tp.text_range(kr_hit.start..kr_hit.end), "덕분\n에");

    // Highlight for "self-attention" covers "self-" on line 1 and "attention" on line 2.
    let hy_hit = &tp.find("self-attention", def)[0];
    assert_eq!(tp.text_range(hy_hit.start..hy_hit.end), "self-\nattention");
}

#[test]
fn search_line_breaks_cover_fullwidth_punct_quotes_dashes_ellipses_and_sea_scripts() {
    let doc = Document::from_bytes(
        unicode_lines_pdf(&[
            "标题：",
            "内容；",
            "真的吗？",
            "是的！",
            "（注释）",
            "继续。",
            "他说",
            "“好”然后——",
            "走了…",
            "完。",
            "UTF-",
            "8 and 64-",
            "bit and non-",
            "ASCII and A-",
            "B.",
            // Spaced dash must keep its space.
            "foo -",
            "4 bar.",
            // Lao, Tibetan, Myanmar (Burmese), Khmer across line breaks.
            "ສະບາຍ",
            "ດີ",
            "བཀྲ་ཤིས",
            "བདེ་ལེགས",
            "မင်္ဂလာ",
            "ပါ",
            "សួស្តី",
            "កម្ពុជា",
        ]),
        None,
    )
    .unwrap();
    let tp = doc.text_page(0).unwrap();
    let def = SearchOptions::default();
    let re = SearchOptions { regex: true, ..Default::default() };

    for (query, regex_pat) in [
        ("标题：内容", "标题：内容"),
        ("内容；真的吗", "内容；真的吗"),
        ("真的吗？是的", r"真的吗\?是的"),
        ("是的！（注释）", r"是的！\(注释\)"),
        ("（注释）继续", r"\(注释\)继续"),
        ("他说\"好\"然后", "他说\"好\"然后"),
        ("然后——走了", "然后--走了"),
        ("走了…完", r"走了\.\.\.完"),
        ("UTF-8", "UTF-8"),
        ("64-bit", "64-bit"),
        ("non-ASCII", "non-ASCII"),
        ("A-B", "A-B"),
        ("foo - 4", "foo - 4"),
        ("ສະບາຍດີ", "ສະບາຍດີ"),
        ("བཀྲ་ཤིསབདེ་ལེགས", "བཀྲ་ཤིསབདེ་ལེགས"),
        ("မင်္ဂလာပါ", "မင်္ဂလာပါ"),
        ("សួស្តីកម្ពុជា", "សួស្តីកម្ពុជា"),
    ] {
        assert_eq!(tp.find(query, def).len(), 1, "literal search for {query:?} failed");
        assert_eq!(tp.find(regex_pat, re).len(), 1, "regex search for {regex_pat:?} failed");
    }

    // Spaced dash "foo - / 4" must not match "foo-4".
    assert!(tp.find("foo-4", def).is_empty());
}

#[test]
fn search_line_breaks_prevent_false_positives_and_preserve_options_and_narrowing() {
    let doc = Document::from_bytes(
        unicode_lines_pdf(&[
            "They resign and foo",
            "bar here.",
            "We use Self-",
            "attention and myself-",
            "attention and state-",
            "of-the-",
            "art plus co\u{00AD}",
            "operate and re\u{2010}",
            "enter and naïve-",
            "bayes and cafe\u{0301}-",
            "au.",
            "Hello 中文 World",
            "a-",
            "a-a-a",
        ]),
        None,
    )
    .unwrap();
    let tp = doc.text_page(0).unwrap();
    let def = SearchOptions::default();
    let whole = SearchOptions { whole_word: true, ..Default::default() };
    let cased = SearchOptions { case_sensitive: true, ..Default::default() };
    let nodiac = SearchOptions { ignore_diacritics: true, ..Default::default() };

    // False-positive guards: no line-break hyphen on "resign", spaces still matter in Latin.
    assert!(tp.find("re-sign", def).is_empty());
    assert!(tp.find("foobar", def).is_empty());
    assert_eq!(tp.find("foo bar", def).len(), 1);
    assert!(tp.find("self--attention", def).is_empty());

    // Multi-line compound spanning two dropped hyphens.
    let sota = tp.find("state-of-the-art", def);
    assert_eq!(sota.len(), 1);
    assert_eq!(sota[0].rects.len(), 3);

    // Soft hyphen (U+00AD) and Unicode hyphen (U+2010).
    assert_eq!(tp.find("cooperate", def).len(), 1);
    assert_eq!(tp.find("co-operate", def).len(), 1);
    assert_eq!(tp.find("reenter", def).len(), 1);
    assert_eq!(tp.find("re-enter", def).len(), 1);

    // Diacritic-insensitive search across a dropped hyphen (both precomposed and decomposed).
    assert_eq!(tp.find("naive-bayes", nodiac).len(), 1);
    assert_eq!(tp.find("cafe-au", nodiac).len(), 1);

    // Case-sensitive search across dropped hyphen and CJK-adjacent spaces.
    assert_eq!(tp.find("Self-attention", cased).len(), 1);
    assert_eq!(tp.find("self-attention", cased).len(), 1); // inside "myself-\nattention"
    assert!(tp.find("Self-Attention", cased).is_empty());
    assert_eq!(tp.find("Hello中文World", cased).len(), 1);
    assert_eq!(tp.find("Hello 中文 World", cased).len(), 1);
    assert!(tp.find("hello中文world", cased).is_empty());

    // Whole-word matches "Self-\nattention" but not "myself-\nattention".
    assert_eq!(tp.find("self-attention", whole).len(), 1);

    // TextIndex memoization / Query::narrows soundness:
    // 1. Typing "self" -> "self-" -> "self-a" -> "self-attention" (default options).
    for q in ["self", "self-", "self-a", "self-attention"] {
        assert!(!find_via_doc(&doc, q, def).is_empty(), "narrowing query {q:?} missed");
    }
    // 2. Typing "-" -> "-attention" must not skip the page even though "-" alone doesn't match a
    //    dropped hyphen.
    let _ = find_via_doc(&doc, "-", def);
    assert_eq!(find_via_doc(&doc, "-attention", def).len(), 2);
    // 3. Whole-word "self" (0 hits) followed by whole-word "self-attention" (1 hit) must NOT
    //    incorrectly skip the page via narrowing.
    assert!(find_via_doc(&doc, "self", whole).is_empty());
    assert_eq!(find_via_doc(&doc, "self-attention", whole).len(), 1);

    // Leading/trailing hyphen queries across a dropped line-break hyphen must include the hyphen
    // glyph in their caret range and highlight rects.
    let trail = tp.find("self-", def);
    assert_eq!(trail.len(), 2); // "Self-" and "myself-"
    assert_eq!(tp.text_range(trail[0].start..trail[0].end), "Self-");
    assert_eq!(trail[0].rects.len(), 1);
    let lead = tp.find("-attention", def);
    assert_eq!(lead.len(), 2);
    assert_eq!(tp.text_range(lead[0].start..lead[0].end), "-\nattention");
    assert_eq!(lead[0].rects.len(), 2);

    // Overlapping dropped-hyphen + literal-hyphen matches ("a-\na-a-a" -> "aa-a-a" with h=1).
    let aa = tp.find("a-a", def);
    assert_eq!(aa.len(), 2, "expected 2 non-overlapping matches of 'a-a', got {aa:?}");
}

#[test]
fn search_line_breaks_handle_invisibles_combining_marks_and_adversarial_hyphens() {
    let def = SearchOptions::default();
    let nodiac = SearchOptions { ignore_diacritics: true, ..Default::default() };

    // Invisible-only lines must not break join / pending_hyphen / CJK joining, and trailing
    // non-SHY invisibles must not hide line-end hyphens.
    let inv_doc = Document::from_bytes(
        unicode_lines_pdf(&[
            "self-",
            "\u{200C}",
            "attention",
            "GPT-",
            "\u{200C}",
            "4",
            "中",
            "\u{200C}",
            "文",
            "co-\u{200C}",
            "op",
            "re\u{200C}-",
            "use",
            // Space + combining mark + CJK (U+00B4 -> ' ' + U+0301; U+309B -> ' ' + U+3099).
            "a\u{00B4}中",
            "中\u{00B4} b",
            "a \u{0301} 中",
            "ア\u{309B}",
            "a\u{00AD}",
            "\u{0301}",
            "café",
        ]),
        None,
    )
    .unwrap();
    let tp = inv_doc.text_page(0).unwrap();
    let re = SearchOptions { regex: true, ..Default::default() };

    assert_eq!(tp.find("self-attention", def).len(), 1);
    assert_eq!(tp.find("selfattention", def).len(), 1);
    assert_eq!(tp.find("GPT-4", def).len(), 1);
    assert_eq!(tp.find("中文", re).len(), 1);
    assert_eq!(tp.find("co-op", def).len(), 1);
    assert_eq!(tp.find("coop", def).len(), 1);
    assert_eq!(tp.find("re-use", def).len(), 1);
    assert_eq!(tp.find("reuse", def).len(), 1);

    // Space + combining mark + CJK and consecutive spaces left by mark filtering.
    assert_eq!(tp.find("a\u{00B4}中", nodiac).len(), 2); // matches both "a\u{00B4}中" and "a \u{0301} 中"
    assert_eq!(tp.find("a中", nodiac).len(), 2);
    assert_eq!(tp.find("中\u{00B4} b", nodiac).len(), 1);
    assert_eq!(tp.find("中b", nodiac).len(), 1);

    // Stripping space before a standalone combining mark must not block matching the preceding CJK.
    assert!(!tp.find("中", def).is_empty());
    assert_eq!(tp.find("ア", def).len(), 1);

    // Query::narrows soundness when !ignore_diacritics (combining mark after old or after '-').
    assert!(find_via_doc(&inv_doc, "a-", def).is_empty());
    assert_eq!(find_via_doc(&inv_doc, "a-\u{0301}", def).len(), 1);
    assert!(find_via_doc(&inv_doc, "cafe", def).is_empty());
    assert_eq!(find_via_doc(&inv_doc, "café", def).len(), 1);

    // Adversarial hyphenated pages: 500 lines of "-\u{00AD}" + "x" / "y" queried with 500 '-' + "y".
    let mut lines_miss: Vec<String> = (0..500).map(|_| "-\u{00AD}".to_string()).collect();
    lines_miss.push("x".into());
    let refs_miss: Vec<&str> = lines_miss.iter().map(String::as_str).collect();
    let doc_miss = Document::from_bytes(unicode_lines_pdf(&refs_miss), None).unwrap();
    let query = format!("{}y", "-".repeat(500));
    assert!(doc_miss.text_page(0).unwrap().find(&query, def).is_empty());

    let mut lines_hit: Vec<String> = (0..500).map(|_| "-\u{00AD}".to_string()).collect();
    lines_hit.push("y".into());
    let refs_hit: Vec<&str> = lines_hit.iter().map(String::as_str).collect();
    let doc_hit = Document::from_bytes(unicode_lines_pdf(&refs_hit), None).unwrap();
    let hits = doc_hit.text_page(0).unwrap().find(&query, def);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].start < hits[0].end);

    // Many invisible-only lines stay O(L) in walk_page.
    let inv_lines: Vec<&str> = (0..2000).map(|i| if i % 2 == 0 { "\u{200C}" } else { "\u{00AD}" }).collect();
    let inv_many = Document::from_bytes(unicode_lines_pdf(&inv_lines), None).unwrap();
    assert!(inv_many.text_page(0).unwrap().find("a", def).is_empty());
}

/// A page-source backend that records which pages `content` interpreted and can fail chosen
/// pages, so tests can tell when search extracts a page again.
struct CountingBackend {
    pages: Vec<String>,
    calls: Arc<Mutex<Vec<usize>>>,
    broken: Arc<Mutex<Vec<bool>>>,
}

impl Backend for CountingBackend {
    fn name(&self) -> &'static str {
        "counting"
    }
    fn page_count(&self) -> usize {
        self.pages.len()
    }
    fn page_size(&self, _page: usize) -> Result<Size> {
        Ok(Size { w: 400.0, h: 100.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, page: usize) -> Result<PageContent> {
        self.calls.lock().unwrap().push(page);
        if self.broken.lock().unwrap().get(page).copied().unwrap_or(false) {
            return Err(Error::new(ErrorKind::Unsupported, format!("page {page} is broken")));
        }
        let mut glyphs = Vec::new();
        for (i, c) in self.pages[page].chars().enumerate() {
            let x = 10.0 + i as f32 * 7.0;
            glyphs.push(RawGlyph {
                text: c.to_string(),
                quad: Quad { points: [Point::new(x, 10.0), Point::new(x + 6.0, 10.0), Point::new(x + 6.0, 22.0), Point::new(x, 22.0)] },
                size: 12.0,
                ..Default::default()
            });
        }
        Ok(PageContent { glyphs, ..Default::default() })
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for CountingBackend {
    fn render(&self, _req: &RenderRequest, _cancel: &CancelToken) -> Result<Bitmap> {
        Ok(Bitmap { width: 1, height: 1, data: vec![255; 4], page_to_pixel: Transform::scale(1.0), truncated: false, provisional: false })
    }
}

fn needle_query() -> Query {
    Query::new("needle", SearchOptions::default()).unwrap()
}

#[test]
fn search_hits_truncates_to_max_matches_on_fresh_and_indexed_pages() {
    let q = needle_query();
    // Page 0 holds three matches and is slow enough to extract that another worker takes page 1
    // (two matches) while page 0 is still unread, so page 1's matches are found before page 0's
    // hits have been delivered.
    let pages = vec![format!("needle needle needle {}", "x ".repeat(4000)), "needle needle".to_string(), "nothing".to_string()];
    for indexed in [false, true] {
        for max_matches in [0usize, 1, 4] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let broken = Arc::new(Mutex::new(vec![false; 3]));
            let doc = Document::from_backend(Box::new(CountingBackend { pages: pages.clone(), calls, broken }));
            if indexed {
                for p in 0..3 {
                    doc.find_on_page(p, &q, usize::MAX).unwrap();
                }
            }
            let req = FindRequest { pages: Some(vec![0, 1, 2]), max_matches, threads: 2, build_index: false, ..FindRequest::new(q.clone()) };
            let mut per_page: Vec<(usize, usize)> = Vec::new();
            doc.search_hits(&req, &CancelToken::new(), |p, hits| {
                per_page.push((p, hits.len()));
                true
            })
            .unwrap();
            let total: usize = per_page.iter().map(|(_, n)| n).sum();
            let expected = match max_matches {
                0 => 0,
                1 => 1,
                4 => 4,
                _ => unreachable!(),
            };
            assert_eq!(total, expected, "indexed={indexed} max_matches={max_matches}: {per_page:?}");
            if max_matches == 4 {
                let page0 = per_page.iter().find(|(p, _)| *p == 0).map_or(0, |(_, n)| *n);
                let page1 = per_page.iter().find(|(p, _)| *p == 1).map_or(0, |(_, n)| *n);
                assert_eq!((page0, page1), (3, 1), "indexed={indexed}: {per_page:?}");
            }
            if max_matches == 1 {
                let page0 = per_page.iter().find(|(p, _)| *p == 0).map_or(0, |(_, n)| *n);
                let page1 = per_page.iter().find(|(p, _)| *p == 1).map_or(0, |(_, n)| *n);
                assert_eq!((page0, page1), (1, 0), "indexed={indexed}: {per_page:?}");
            }
        }
    }
}

#[test]
fn search_hits_extracts_already_indexed_pages_lazily_and_propagates_errors() {
    let q = needle_query();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let broken = Arc::new(Mutex::new(vec![false; 3]));
    let doc = Document::from_backend(Box::new(CountingBackend {
        pages: vec!["needle needle".to_string(), "needle".to_string(), "needle".to_string()],
        calls: calls.clone(),
        broken: broken.clone(),
    }));
    for p in 0..3 {
        doc.find_on_page(p, &q, usize::MAX).unwrap();
    }
    assert_eq!(*calls.lock().unwrap(), vec![0, 1, 2], "indexing extracted each page once");
    calls.lock().unwrap().clear();
    for p in 1..3 {
        broken.lock().unwrap()[p] = true;
    }

    // Stopping after the first hit page resolves only that page's hits: the later indexed
    // pages are never extracted again, so their armed errors never happen.
    let req = FindRequest { pages: Some(vec![0, 1, 2]), max_matches: usize::MAX, threads: 1, build_index: false, ..FindRequest::new(q.clone()) };
    let mut seen = Vec::new();
    doc.search_hits(&req, &CancelToken::new(), |p, hits| {
        seen.push((p, hits.len()));
        false
    })
    .unwrap();
    assert_eq!(seen, vec![(0, 2)]);
    assert_eq!(*calls.lock().unwrap(), vec![0]);

    // Reaching max_matches on page 0 leaves no room on the later matching pages: they are
    // delivered empty and not extracted either.
    calls.lock().unwrap().clear();
    let req_capped = FindRequest { max_matches: 1, ..req };
    let mut seen = Vec::new();
    doc.search_hits(&req_capped, &CancelToken::new(), |p, hits| {
        seen.push((p, hits.len()));
        true
    })
    .unwrap();
    assert_eq!(seen, vec![(0, 1), (1, 0), (2, 0)]);
    assert_eq!(*calls.lock().unwrap(), vec![0]);

    // Without an early stop or cap, a hit page whose lazy extraction fails surfaces the error
    // after the earlier pages were delivered.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let broken = Arc::new(Mutex::new(vec![false; 2]));
    let doc = Document::from_backend(Box::new(CountingBackend {
        pages: vec!["needle".to_string(), "needle".to_string()],
        calls,
        broken: broken.clone(),
    }));
    for p in 0..2 {
        doc.find_on_page(p, &q, usize::MAX).unwrap();
    }
    broken.lock().unwrap()[1] = true;
    let req = FindRequest { pages: Some(vec![0, 1]), max_matches: usize::MAX, threads: 1, build_index: false, ..FindRequest::new(q) };
    let mut seen = Vec::new();
    let err = doc
        .search_hits(&req, &CancelToken::new(), |p, hits| {
            seen.push((p, hits.len()));
            true
        })
        .unwrap_err();
    assert_eq!(seen, vec![(0, 1)]);
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

#[test]
fn search_page_transient_respects_max_matches_and_does_not_fill_page_caches() {
    let q = needle_query();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let doc = Document::from_backend(Box::new(CountingBackend {
        pages: vec!["needle needle needle".to_string(), "nothing".to_string()],
        calls: calls.clone(),
        broken: Arc::new(Mutex::new(vec![false; 2])),
    }));
    for (max_matches, want) in [(0usize, 0usize), (1, 1), (2, 2), (usize::MAX, 3)] {
        let (tp, hits) = doc.search_page_transient(0, &q, max_matches).unwrap();
        assert_eq!(tp.page, 0);
        assert_eq!(hits.len(), want, "max_matches={max_matches}");
        assert!(hits.iter().all(|h| h.page == 0 && h.start < h.end && !h.rects.is_empty()));
        for h in &hits {
            assert_eq!(tp.text_range(h.start..h.end), "needle");
        }
    }
    // Each call extracted the page again (nothing was kept in the text or OCR region caches).
    assert_eq!(calls.lock().unwrap().len(), 4);
    assert!(doc.ocr_regions_known(0).is_none());
    assert!(doc.cached_analysis(0).is_none());
    // A cached text layer still gains its OCR plan through the ordinary page path.
    let _ = doc.text_page(0).unwrap();
    assert!(doc.ocr_regions_known(0).is_some());
    assert!(doc.cached_analysis(0).is_some());
}

#[test]
fn snippets_cover_utf8_line_breaks_truncation_and_search_options() {
    let a70 = "a".repeat(70);
    let doc = Document::from_bytes(
        unicode_lines_pdf(&[
            "We use self-",
            "attention and naïve café",
            "alpha bravo charlie delta echo foxtrot golf hotel india juliet",
            "kilo lima mike november oscar papa quebec romeo sierra tango uniform",
            "victor whiskey xray yankee zulu",
            a70.as_str(),
            a70.as_str(),
            "Hello Hello world hello",
        ]),
        None,
    )
    .unwrap();
    let tp = doc.text_page(0).unwrap();
    let def = SearchOptions::default();

    // Multi-byte UTF-8 match on a line, with context crossing a line break: no newline survives
    // and the highlight is an exact slice of the snippet text on char boundaries.
    let hits = tp.find("naïve café", def);
    assert_eq!(hits.len(), 1);
    let s = tp.snippet(hits[0].start..hits[0].end, 30);
    assert_eq!(&s.text[s.highlight.clone()], "naïve café");
    assert!(!s.text.contains('\n'));
    assert!(s.text.contains("attention and naïve café"), "got: {:?}", s.text);
    assert!(s.text.is_char_boundary(s.highlight.start) && s.text.is_char_boundary(s.highlight.end));

    // Mid-text context clips at a word boundary and marks both ends with an ellipsis.
    let hits = tp.find("kilo", def);
    assert_eq!(hits.len(), 1);
    let s = tp.snippet(hits[0].start..hits[0].end, 12);
    assert_eq!(&s.text[s.highlight.clone()], "kilo");
    assert!(s.text.starts_with('…') && s.text.ends_with('…'));
    let before = &s.text[..s.highlight.start];
    assert!(before == "…" || before.ends_with(' '), "mid-word start: {before:?}");
    let after = &s.text[s.highlight.end..];
    assert!(after == "…" || after.starts_with(' '), "mid-word end: {after:?}");

    // Zero context keeps ellipses on both sides without extra words.
    let s0 = tp.snippet(hits[0].start..hits[0].end, 0);
    assert_eq!(s0.text, "…kilo…");
    assert_eq!(&s0.text[s0.highlight.clone()], "kilo");

    // A match longer than 120 characters truncates cleanly to 119 chars plus an ellipsis.
    let re = SearchOptions { regex: true, ..Default::default() };
    let hits = tp.find("a+ a+", re);
    assert_eq!(hits.len(), 1);
    let s = tp.snippet(hits[0].start..hits[0].end, 4);
    assert!(s.text.chars().count() > 120, "expected surrounding context: {:?}", s.text);
    assert!(s.text.ends_with('…'));
    let matched = &s.text[s.highlight.clone()];
    assert_eq!(matched.chars().count(), 120);
    assert!(matched.starts_with("aaaa") && matched.ends_with('…'));
    assert!(s.text.is_char_boundary(s.highlight.start) && s.text.is_char_boundary(s.highlight.end));

    // Case-sensitive, whole-word and regex options are honored by snippets_for and search_snippets.
    let cased = SearchOptions { case_sensitive: true, ..Default::default() };
    let whole = SearchOptions { whole_word: true, ..Default::default() };

    let q = Query::new("Hello", def).unwrap();
    let (_, raw) = doc.find_on_page(0, &q, usize::MAX).unwrap();
    let snips = tp.snippets_for(&raw, 5);
    assert_eq!(snips.len(), 3);
    assert_eq!(snips.iter().map(|s| &s.text[s.highlight.clone()]).collect::<Vec<_>>(), vec!["Hello", "Hello", "hello"]);

    let q = Query::new("Hello", cased).unwrap();
    let snips = doc.search_snippets(0, &q, 5).unwrap();
    assert_eq!(snips.len(), 2);
    assert!(snips.iter().all(|s| &s.text[s.highlight.clone()] == "Hello"));
    let expect = tp.find_query(&q).iter().map(|h| tp.snippet(h.start..h.end, 5)).collect::<Vec<_>>();
    assert_eq!(snips, expect);

    assert!(tp.find("hell", whole).is_empty());
    let q = Query::new("hell", whole).unwrap();
    assert!(doc.search_snippets(0, &q, 5).unwrap().is_empty());
    let q = Query::new("hello", whole).unwrap();
    assert_eq!(doc.search_snippets(0, &q, 5).unwrap().len(), 3);

    let q = Query::new("w[a-z]+d", re).unwrap();
    let snips = doc.search_snippets(0, &q, 5).unwrap();
    assert_eq!(snips.len(), 1);
    assert_eq!(&snips[0].text[snips[0].highlight.clone()], "world");

    // No match, an out-of-range page, and out-of-range or reversed snippet ranges.
    let q = Query::new("nowhere", def).unwrap();
    assert!(doc.search_snippets(0, &q, 5).unwrap().is_empty());
    assert!(doc.search_snippets(99, &q, 5).is_err());

    let len = tp.chars.len();
    let s = tp.snippet(len + 50..len + 100, 8);
    assert_eq!(s.highlight.start, s.highlight.end);
    assert_eq!(&s.text[s.highlight.clone()], "");
    assert!(s.text.is_char_boundary(s.highlight.start));
    #[allow(clippy::reversed_empty_ranges)]
    let s = tp.snippet(5..2, 4);
    assert!(s.highlight.start <= s.highlight.end);
    assert_eq!(&s.text[s.highlight.clone()], "");
}
