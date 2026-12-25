//! Reading one shared document from several threads at once, as the apps do: page sizes, the
//! text layer (text, words, characters), search, the outline, links, selections and renders,
//! some with cancel tokens cancelled before or during the call. Every answer is checked against
//! the same call made once, alone, on a freshly opened copy of the same bytes. A cancelled call
//! may answer with a cancellation or with the whole, correct result, never with part of it.

use reader_core::outline::GenerateFrom;
use reader_core::{CancelToken, Document, Error, ErrorKind, FindEvent, FindRequest, Granularity, OutlineItem, PixelRect, Point, Query, RenderRequest, SearchOptions, SearchOrder, Selection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tear_host::{expect_eq, g, Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use crate::common;

/// Planted in this host, not in the core: a search stopped by a cancel from its own callback
/// hands back the pages it delivered as if they were all.
const BUG: &str = "cancelled-find-passes-partial";
const HOST: &str = "shelf";

/// The written fixture's pages, told apart by their sizes.
const SIZES: [(u32, u32); 6] = [(300, 420), (320, 400), (340, 440), (300, 420), (360, 380), (310, 450)];
const LINES: [&str; 9] = [
    "The quick brown fox jumps over the lazy dog.",
    "Lorem ipsum dolor sit amet, consectetur",
    "adipiscing elit, sed do eiusmod tempor.",
    "Pack my box with five dozen liquor jugs.",
    "How vexingly quick daft zebras jump!",
    "The five boxing wizards jump quickly.",
    "Sphinx of black quartz, judge my vow.",
    "A wizard's job is to vex chumps quickly in fog.",
    "Quick zephyrs blow, vexing daft Jim.",
];
const CHAPTERS: [&str; 6] = ["One", "Two", "Three", "Four", "Five", "Six"];
/// Queries, the last a regular expression. Some narrow others ("o", "ox", "fox"), as typing does.
const QUERIES: [&str; 11] = ["o", "ox", "fox", "quick", "Quick", "quick brown", "jump", "hyphenated", "zebra", "xyzzy", "j[a-z]+"];
const SCALES: [f32; 2] = [0.5, 1.25];
const REGIONS: [Option<(u32, u32, u32, u32)>; 3] = [None, Some((0, 0, 96, 96)), Some((80, 120, 128, 128))];
/// A point on a page.
type At = (usize, (f32, f32));
/// Selections dragged on the written fixture: from a point to a point, by unit (char, word, line).
const SELECTIONS: [(At, At, usize); 6] = [
    ((0, (40.0, 85.0)), (0, (150.0, 110.0)), 0),
    ((0, (60.0, 85.0)), (2, (100.0, 120.0)), 1),
    ((1, (36.0, 60.0)), (1, (200.0, 60.0)), 2),
    ((2, (50.0, 100.0)), (4, (80.0, 150.0)), 0),
    ((5, (10.0, 10.0)), (5, (290.0, 440.0)), 0),
    ((3, (100.0, 95.0)), (3, (40.0, 95.0)), 1),
];
const TOKENS: usize = 2;
/// Text index budgets an app sets under memory pressure: none, a page or two, the default.
const BUDGETS: [usize; 3] = [0, 2000, 128 << 20];
/// Spins before a cancel, so it lands at the start of a call in the same round or in its middle.
const DELAYS: [u32; 4] = [0, 2_000, 8_000, 30_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cancel {
    No,
    /// A token already cancelled when the call starts.
    Before,
    /// One of the trial's shared tokens, which a cancel in the same round may set mid-call.
    Token(usize),
    /// Cancelled from another thread while the call runs, after one of the delays.
    During(usize),
    /// Cancelled from the search's own callback, at the first page it delivers.
    InCallback,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    PageSize { doc: usize, page: usize },
    PageSizes { doc: usize },
    Outline { doc: usize },
    Links { doc: usize, page: usize },
    Text { doc: usize, page: usize },
    Words { doc: usize, page: usize },
    Chars { doc: usize, page: usize },
    Analyze { doc: usize, page: usize },
    Select { sel: usize },
    /// quick: a placeholder from another scale's display list will do while this one records.
    Render { doc: usize, page: usize, scale: usize, region: usize, into: bool, quick: bool, cancel: Cancel },
    Styled { doc: usize, page: usize },
    Annots { doc: usize, page: usize },
    Search { doc: usize, query: usize, opts: usize, cancel: Cancel },
    Find { doc: usize, query: usize, opts: usize, start: usize, outward: bool, cap: bool, cancel: Cancel },
    FindOnPage { doc: usize, page: usize, query: usize, opts: usize },
    Generate { doc: usize, from: usize, cancel: Cancel },
    Trim { doc: usize },
    Budget { doc: usize, budget: usize },
    Cancel { token: usize, delay: usize },
}

impl Action {
    fn cancel_mut(&mut self) -> Option<&mut Cancel> {
        match self {
            Action::Render { cancel, .. } | Action::Search { cancel, .. } | Action::Find { cancel, .. } | Action::Generate { cancel, .. } => Some(cancel),
            _ => None,
        }
    }

    fn cancel(&self) -> Cancel {
        self.clone().cancel_mut().map_or(Cancel::No, |c| *c)
    }

    fn doc(&self) -> usize {
        match *self {
            Action::Select { .. } | Action::Cancel { .. } => 0,
            Action::PageSize { doc, .. } | Action::PageSizes { doc } | Action::Outline { doc } | Action::Links { doc, .. } | Action::Text { doc, .. } => doc,
            Action::Words { doc, .. } | Action::Chars { doc, .. } | Action::Analyze { doc, .. } | Action::Render { doc, .. } | Action::Search { doc, .. } => doc,
            Action::Styled { doc, .. } | Action::Annots { doc, .. } => doc,
            Action::Find { doc, .. } | Action::FindOnPage { doc, .. } | Action::Generate { doc, .. } | Action::Trim { doc } | Action::Budget { doc, .. } => doc,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Action::PageSize { .. } => "page-size",
            Action::PageSizes { .. } => "page-sizes",
            Action::Outline { .. } => "outline",
            Action::Links { .. } => "links",
            Action::Text { .. } => "text",
            Action::Words { .. } => "words",
            Action::Chars { .. } => "chars",
            Action::Analyze { .. } => "analyze",
            Action::Select { .. } => "selection",
            Action::Render { .. } => "render",
            Action::Styled { .. } => "styled-page",
            Action::Annots { .. } => "annots",
            Action::Search { .. } => "search",
            Action::Find { .. } => "find",
            Action::FindOnPage { .. } => "find-on-page",
            Action::Generate { .. } => "generate-outline",
            Action::Trim { .. } => "trim",
            Action::Budget { .. } => "budget",
            Action::Cancel { .. } => "cancel",
        }
    }

    /// Whether the answer is compared: trimming and budgets answer nothing, a cancel is no call.
    fn judged(&self) -> bool {
        !matches!(self, Action::Trim { .. } | Action::Budget { .. } | Action::Cancel { .. })
    }
}

fn stream(s: &str) -> String {
    format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len())
}

/// Six pages of text in the standard fonts, with an outline, two links, a word hyphenated across
/// lines and a kerned line.
fn fixture() -> Vec<u8> {
    let n = SIZES.len();
    let page_obj = |i: usize| 8 + 2 * i;
    let item_obj = |i: usize| 8 + 2 * n + i;
    let (sub, links) = (item_obj(n), item_obj(n) + 2);
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", (0..n).map(|i| format!("{} 0 R", page_obj(i))).collect::<Vec<_>>().join(" ")),
        format!("<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>", item_obj(0), item_obj(n - 1), n + 2),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
    ];
    for (i, &(w, h)) in SIZES.iter().enumerate() {
        let annots = match i {
            0 => format!(" /Annots [{links} 0 R]"),
            1 => format!(" /Annots [{} 0 R]", links + 1),
            _ => String::new(),
        };
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R /F4 7 0 R >> >> /Contents {} 0 R{annots} >>",
            page_obj(i) + 1
        ));
        let mut s = format!("BT /F4 16 Tf 36 {} Td ({} Chapter {}) Tj ET\n", h - 50, i + 1, CHAPTERS[i]);
        s += &format!("BT /F1 10 Tf 13 TL 36 {} Td", h - 80);
        for k in 0..4 {
            s += &format!(" ({}) Tj T*", LINES[(i + k) % LINES.len()]);
        }
        s += " ET\n";
        s += &format!("BT /F2 11 Tf 14 TL 36 {} Td", h - 160);
        for k in 0..3 {
            s += &format!(" ({}) Tj T*", LINES[(2 * i + k + 5) % LINES.len()]);
        }
        if i == 2 {
            s += " (This line ends with a word hyphen-) Tj T* (ated across lines, then more.) Tj T*";
        }
        if i == 3 {
            s += " [(Sphinx) -250 (of black) -250 (quartz.)] TJ T*";
        }
        s += " ET\n";
        s += &format!("BT /F3 9 Tf 36 30 Td (Page {} of {n}) Tj ET", i + 1);
        objs.push(stream(&s));
    }
    // Chapters, chapter two with two sections.
    let dest = |p: usize, top: u32| format!("[{} 0 R /XYZ 0 {top} 0]", page_obj(p));
    for i in 0..n {
        let mut d = format!("<< /Title ({} Chapter {}) /Parent 3 0 R /Dest {}", i + 1, CHAPTERS[i], dest(i, SIZES[i].1 - 40));
        if i > 0 {
            d += &format!(" /Prev {} 0 R", item_obj(i - 1));
        }
        if i + 1 < n {
            d += &format!(" /Next {} 0 R", item_obj(i + 1));
        }
        if i == 1 {
            d += &format!(" /First {sub} 0 R /Last {} 0 R /Count 2", sub + 1);
        }
        objs.push(d + " >>");
    }
    objs.push(format!("<< /Title (2.1 Section) /Parent {} 0 R /Next {} 0 R /Dest {} >>", item_obj(1), sub + 1, dest(1, 300)));
    objs.push(format!("<< /Title (2.2 Section) /Parent {} 0 R /Prev {sub} 0 R /Dest {} >>", item_obj(1), dest(2, 250)));
    objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [36 300 200 320] /Border [0 0 0] /Dest {} >>", dest(3, 400)));
    objs.push("<< /Type /Annot /Subtype /Link /Rect [36 200 220 215] /Border [0 0 0] /A << /S /URI /URI (https://example.com/) >> >>".into());
    common::pdf(&objs)
}

/// Twelve pages, each saying its number; page 6's dictionary has a stray ")" (the shape of the
/// core's page order test, where pages read in parallel were once renumbered).
fn unreadable_page() -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), String::new(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string()];
    let mut kids = Vec::new();
    for n in 1..=12 {
        let (page, content) = (objs.len() + 1, objs.len() + 2);
        kids.push(format!("{page} 0 R"));
        let stray = if n == 6 { " )" } else { "" };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 {}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R{stray} >>", 300 + n));
        objs.push(stream(&format!("BT /F1 12 Tf 40 40 Td (Page {n}) Tj ET")));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count 12 >>", kids.join(" "));
    common::pdf(&objs)
}

/// Two nodes of two pages: the first lists one page twice, the second that page and another.
fn page_listed_twice() -> Vec<u8> {
    let content = |s: &str| stream(&format!("BT /F1 12 Tf 20 20 Td ({s}) Tj ET"));
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 4 >>".into(),
        "<< /Type /Pages /Parent 2 0 R /Kids [5 0 R 5 0 R] /Count 2 >>".into(),
        "<< /Type /Pages /Parent 2 0 R /Kids [5 0 R 6 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Resources << /Font << /F1 9 0 R >> >> /Contents 7 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 300] /Resources << /Font << /F1 9 0 R >> >> /Contents 8 0 R >>".into(),
        content("Short"),
        content("Tall"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

/// One page of paths and large type only: its display list draws larger scales too (a tile zoomed
/// in is drawn from a smaller scale's list).
fn figures() -> Vec<u8> {
    let s = "0.2 0.4 0.8 rg BT /F1 40 Tf 20 290 Td (Big Type) Tj ET
             1 0 0 RG 3 w [6 3] 0 d 10 10 m 300 340 l S
             0 0.6 0 rg 160 180 m 160 235 205 280 260 280 c 300 280 310 235 310 180 c 300 125 260 80 260 80 c f
             0.9 0.5 0.1 rg 40 60 120 90 re f
             q /G1 gs 0.5 0 0 0.5 50 150 cm 0 0 1 rg 0 0 m 100 0 l 50 86 l h f Q";
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 360] /Resources << /Font << /F1 5 0 R >> /ExtGState << /G1 6 0 R >> >> /Contents 4 0 R >>".into(),
        stream(s),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
        "<< /Type /ExtGState /ca 0.5 >>".into(),
    ])
}

/// More pages than the core keeps text for (48), so text is let go and read again under searches.
fn long() -> Vec<u8> {
    let n = 60;
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), String::new(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string()];
    let mut kids = Vec::new();
    for i in 0..n {
        let (page, content) = (objs.len() + 1, objs.len() + 2);
        kids.push(format!("{page} 0 R"));
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"));
        let lines: Vec<String> = (0..3).map(|k| format!("({})", LINES[(i * 7 + k) % LINES.len()])).collect();
        objs.push(stream(&format!("BT /F1 10 Tf 13 TL 20 160 Td (Page {}) Tj T* {} Tj T* {} Tj T* {} Tj ET", i + 1, lines[0], lines[1], lines[2])));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" "));
    common::pdf(&objs)
}

/// The documents read: the written fixture, blank pages, figures, a long one, two broken page
/// trees, then two hostile files from the core's own tests.
fn documents() -> &'static Vec<(String, Vec<u8>)> {
    static DOCS: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();
    DOCS.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../crates/core/tests/fixtures");
        let mut out = vec![
            ("text.pdf".to_string(), fixture()),
            ("blank.pdf".to_string(), common::pages_by_width(&[200, 300])),
            ("figures.pdf".to_string(), figures()),
            ("long.pdf".to_string(), long()),
            ("unreadable-page.pdf".to_string(), unreadable_page()),
            ("page-listed-twice.pdf".to_string(), page_listed_twice()),
        ];
        for name in ["recursive_xobject.pdf", "cyclic_page_tree.pdf"] {
            if let Ok(b) = std::fs::read(dir.join(name)) {
                out.push((name.to_string(), b));
            }
        }
        out
    })
}

fn search_options(query: usize, opts: usize) -> SearchOptions {
    let regex = query == QUERIES.len() - 1;
    match opts {
        1 => SearchOptions { case_sensitive: true, regex, ..Default::default() },
        2 => SearchOptions { whole_word: true, regex, ..Default::default() },
        3 => SearchOptions { ignore_diacritics: true, regex, ..Default::default() },
        _ => SearchOptions { regex, ..Default::default() },
    }
}

fn rect(r: &reader_core::Rect) -> Value {
    json!([r.x0, r.y0, r.x1, r.y1])
}

fn fnv(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn flat_outline(items: &[OutlineItem]) -> Value {
    let mut flat = Vec::new();
    OutlineItem::walk(items, &mut flat, 0);
    flat.iter().map(|(d, i)| json!([d, i.title, i.page, i.top, i.open])).collect()
}

/// One call on doc, its answer as data; cancel is the call's token.
fn call(doc: &Document, a: &Action, cancel: &CancelToken, plant: bool) -> Result<Value, Error> {
    Ok(match *a {
        Action::PageSize { page, .. } => {
            let s = doc.page_size(page)?;
            json!([s.w, s.h])
        }
        Action::PageSizes { .. } => doc.page_sizes().iter().map(|s| json!([s.w, s.h])).collect(),
        Action::Outline { .. } => flat_outline(&doc.outline()),
        Action::Links { page, .. } => doc.links(page).iter().map(|l| json!([l.rect, format!("{:?}", l.target)])).collect(),
        Action::Text { page, .. } => json!(doc.text_page(page)?.text()),
        Action::Words { page, .. } => {
            let tp = doc.text_page(page)?;
            let words: Vec<Value> = tp.words.iter().map(|w| json!([tp.text_range(w.chars.clone()), w.chars.start, w.chars.end, rect(&w.bbox)])).collect();
            let lines: Vec<Value> = tp.lines.iter().map(|l| json!([l.chars.start, l.chars.end, l.words.start, l.words.end, rect(&l.bbox), l.rtl, l.hyphenated])).collect();
            json!({ "words": words, "lines": lines })
        }
        Action::Chars { page, .. } => {
            let tp = doc.text_page(page)?;
            tp.chars.iter().map(|c| json!([c.c.to_string(), c.quad.points.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>(), c.size, c.synthetic, c.style])).collect()
        }
        Action::Analyze { page, .. } => {
            let x = doc.analyze(page)?;
            json!([format!("{:?}", x.kind), x.chars, x.images, x.image_coverage, x.paths, x.ocr])
        }
        Action::Select { sel } => {
            let ((pa, a), (pb, b), unit) = SELECTIONS[sel];
            let unit = [Granularity::Char, Granularity::Word, Granularity::Line][unit];
            let ta = doc.text_page(pa)?;
            let mut s = Selection::start(&ta, ta.caret_at(Point { x: a.0, y: a.1 }), unit);
            let tb = doc.text_page(pb)?;
            s.extend(&tb, tb.caret_at(Point { x: b.0, y: b.1 }));
            let (from, to) = s.range();
            let mut rects = Vec::new();
            for p in from.page..=to.page {
                let tp = doc.text_page(p)?;
                if let Some(r) = s.page_range(p, tp.chars.len()) {
                    rects.push(json!([p, tp.range_rects(r).iter().map(rect).collect::<Vec<_>>()]));
                }
            }
            json!({ "text": doc.selection_text(&s)?, "range": [[from.page, from.index], [to.page, to.index]], "rects": rects })
        }
        Action::Render { page, scale, region, into, quick, .. } => {
            let mut req = RenderRequest::page(page, SCALES[scale]);
            req.provisional_ok = quick;
            if let Some((x, y, w, h)) = REGIONS[region] {
                req = req.region(PixelRect::new(x, y, w, h));
            }
            let b = if into {
                // The caller's own buffer, rows wider than the region as a texture's are.
                let r = req.resolved_region(doc.page_size(page)?);
                let stride = r.w + 8;
                let mut px = vec![0u8; stride as usize * r.h as usize * 4];
                let mut b = doc.render_into(&req, &mut px, stride, cancel)?;
                b.data = px.chunks(stride as usize * 4).flat_map(|row| row[..r.w as usize * 4].to_vec()).collect();
                b
            } else {
                doc.render(&req, cancel)?
            };
            json!({ "w": b.width, "h": b.height, "pixels": fnv(&b.data), "truncated": b.truncated, "provisional": b.provisional })
        }
        Action::Styled { page, .. } => {
            let (tp, content) = doc.styled_page(page)?;
            let styles: Vec<Value> = tp.styles.iter().map(|s| json!([s.name, s.weight, s.bold, s.italic, s.mono])).collect();
            json!({ "text": tp.text(), "styles": styles, "glyphs": content.glyphs.len(), "paths": content.paths })
        }
        Action::Annots { page, .. } => doc.annots(page).iter().map(|a| json!([a.subtype, a.index, a.rect, a.contents])).collect(),
        Action::Search { query, opts, cancel: mode, .. } => {
            let mut hits = Vec::new();
            doc.search(QUERIES[query], search_options(query, opts), 0..doc.page_count(), cancel, |page, hs| {
                if mode == Cancel::InCallback {
                    cancel.cancel();
                }
                hits.extend(hs.iter().map(|h| json!([page, h.page, h.start, h.end, h.rects.iter().map(rect).collect::<Vec<_>>()])));
                true
            })?;
            json!(hits)
        }
        Action::Find { query, opts, start, outward, cap, cancel: mode, .. } => {
            let q = Query::new(QUERIES[query], search_options(query, opts))?;
            let order = if outward { SearchOrder::Outward } else { SearchOrder::Forward };
            let mut req = FindRequest { start, order, ..FindRequest::new(q) };
            if cap {
                req.max_matches = 20;
            }
            let mut pages = Vec::new();
            let mut last = None;
            let sum = doc.find(&req, cancel, |e| {
                match e {
                    FindEvent::Page(pm) => {
                        if mode == Cancel::InCallback {
                            cancel.cancel();
                        }
                        pages.push(json!([pm.page, pm.count, pm.matches.iter().map(|m| [m.start, m.end]).collect::<Vec<_>>()]));
                    }
                    FindEvent::Progress(p) => last = Some(p),
                }
                true
            });
            match sum {
                Ok(s) => {
                    let p = s.progress;
                    let fin = last.map(|l| json!([l.pages_searched, l.pages_total, l.hits, l.pages_with_hits]));
                    json!({ "pages": pages, "progress": [p.pages_searched, p.pages_total, p.hits, p.pages_with_hits], "last_event": fin })
                }
                // The planted bug: the cancellation swallowed, the pages so far handed back.
                Err(e) if plant && e.kind == ErrorKind::Cancelled && mode == Cancel::InCallback => {
                    let fin = last.map(|l| json!([l.pages_searched, l.pages_total, l.hits, l.pages_with_hits]));
                    json!({ "pages": pages, "progress": fin, "last_event": fin })
                }
                Err(e) => return Err(e),
            }
        }
        Action::FindOnPage { page, query, opts, .. } => {
            let q = Query::new(QUERIES[query], search_options(query, opts))?;
            let (n, m) = doc.find_on_page(page, &q, 1000)?;
            json!([n, m.iter().map(|m| [m.start, m.end]).collect::<Vec<_>>()])
        }
        Action::Generate { from, .. } => {
            let from = [GenerateFrom::Auto, GenerateFrom::Toc, GenerateFrom::Headings][from];
            let got = doc.generate_outline(from, cancel)?;
            json!({ "source": format!("{:?}", got.source), "items": flat_outline(&got.items) })
        }
        Action::Trim { .. } => {
            doc.trim_text();
            Value::Null
        }
        Action::Budget { budget, .. } => {
            doc.set_text_index_budget(BUDGETS[budget]);
            Value::Null
        }
        Action::Cancel { .. } => Value::Null,
    })
}

type Answer = Result<Value, Error>;

/// The call made once, alone and uncancelled, on a fresh copy of the document; kept for the
/// process, as it's the same every time.
fn reference(a: &Action) -> Answer {
    static REFS: OnceLock<Mutex<HashMap<String, Answer>>> = OnceLock::new();
    let mut a = a.clone();
    if let Some(c) = a.cancel_mut() {
        *c = Cancel::No;
    }
    let key = serde_json::to_string(&a).unwrap_or_default();
    let mut refs = REFS.get_or_init(Default::default).lock().unwrap();
    if let Some(r) = refs.get(&key) {
        return r.clone();
    }
    let r = Document::from_bytes(documents()[a.doc()].1.clone(), None).and_then(|d| call(&d, &a, &CancelToken::new(), false));
    refs.insert(key, r.clone());
    r
}

pub struct Shelf {
    docs: Vec<Document>,
    tokens: Mutex<Vec<CancelToken>>,
    dir: PathBuf,
    bug: bool,
}

impl Shelf {
    /// Each step starts with every shared token live again.
    fn renew_tokens(&self) {
        for t in self.tokens.lock().unwrap().iter_mut() {
            if t.is_cancelled() {
                *t = CancelToken::new();
            }
        }
    }
}

fn answer_json(a: &Answer) -> Value {
    match a {
        Ok(v) => tidy(v),
        Err(e) => json!({ "error": e.code(), "message": e.message }),
    }
}

/// The value with -0 as 0, which tear's JSON can't carry.
fn tidy(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.as_f64() == Some(0.0) => json!(0),
        Value::Array(a) => a.iter().map(tidy).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), tidy(v))).collect::<serde_json::Map<_, _>>().into(),
        _ => v.clone(),
    }
}

/// What a call answered: its answer, or that it was cancelled (and whether its token was).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Got {
    Answer(Value),
    Cancelled { token_cancelled: bool, message: String },
}

/// Performs a on the shared document.
fn perform(app: &Shelf, a: Action) -> Got {
    if let Action::Cancel { token, delay } = a {
        let t = app.tokens.lock().unwrap()[token].clone();
        for _ in 0..DELAYS[delay] {
            std::hint::spin_loop();
        }
        t.cancel();
        return Got::Answer(json!("cancelled"));
    }
    let mode = a.cancel();
    let token = match mode {
        Cancel::No | Cancel::InCallback | Cancel::During(_) => CancelToken::new(),
        Cancel::Before => {
            let t = CancelToken::new();
            t.cancel();
            t
        }
        Cancel::Token(i) => app.tokens.lock().unwrap()[i].clone(),
    };
    let got = match mode {
        Cancel::During(d) => std::thread::scope(|s| {
            let t = token.clone();
            s.spawn(move || {
                for _ in 0..DELAYS[d] {
                    std::hint::spin_loop();
                }
                t.cancel();
            });
            call(&app.docs[a.doc()], &a, &token, app.bug)
        }),
        _ => call(&app.docs[a.doc()], &a, &token, app.bug),
    };
    match got {
        Err(e) if e.kind == ErrorKind::Cancelled => Got::Cancelled { token_cancelled: token.is_cancelled(), message: e.to_string() },
        got => Got::Answer(answer_json(&got)),
    }
}

/// A call's answer judged against the reference: the same, or cancelled when it was asked to be,
/// or a placeholder of the right size when one was asked for.
fn judge(a: &Action, got: Got) -> Result<(), Failure> {
    let name = a.name();
    let expected = answer_json(&reference(a));
    match got {
        Got::Cancelled { token_cancelled, message } => {
            if a.cancel() == Cancel::No || !token_cancelled {
                return Err(Failure::assert(format!("{name}-cancelled-only-when-asked"), format!("{message} with no cancel")));
            }
            Ok(())
        }
        Got::Answer(v) if v == expected => Ok(()),
        // A placeholder asked for, and marked as one: the region's size is all it promises.
        Got::Answer(v) if v["provisional"] == json!(true) && matches!(a, Action::Render { quick: true, .. }) => {
            expect_eq!("placeholder-size", [&v["w"], &v["h"]], [&expected["w"], &expected["h"]]);
            Ok(())
        }
        Got::Answer(v) => Err(Failure::mismatch(format!("{name}-matches-reference"), expected, v)),
    }
}

/// How a call's token is cancelled; from its own callback only for the searches, which have one.
fn cancels(callback: bool) -> GenDesc {
    let mut of = vec![
        (3, g::constant(Cancel::No)),
        (1, g::constant(Cancel::Before)),
        (2, g::object([("Token", g::int(0, TOKENS as i64 - 1))])),
        (3, g::object([("During", g::int(0, DELAYS.len() as i64 - 1))])),
    ];
    if callback {
        of.push((1, g::constant(Cancel::InCallback)));
    }
    g::frequency(of)
}

fn variant(name: &str, fields: Vec<(&str, GenDesc)>) -> GenDesc {
    g::object([(name, g::object(fields))])
}

/// The documents, opened once from their written files for a trial, read from several threads.
pub struct ShelfHost;

impl Host for ShelfHost {
    type App = Shelf;
    type Action = Action;
    type Reply = Got;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Shelf, Failure> {
        let dir = common::trial_dir(ctx, "reading")?;
        let mut docs = Vec::new();
        for (name, bytes) in documents() {
            let path = dir.join(name);
            common::ok("write-fixture", std::fs::write(&path, bytes))?;
            docs.push(common::ok("open", Document::open(&path))?);
        }
        let tokens = Mutex::new((0..TOKENS).map(|_| CancelToken::new()).collect());
        Ok(Shelf { docs, tokens, dir, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, app: &mut Shelf, action: Action, _ctx: &HostCtx) -> Result<Got, Failure> {
        app.renew_tokens();
        Ok(perform(app, action))
    }

    // A concurrent step's calls start together, each on a thread of its own.
    fn round(&self, app: &mut Shelf, actions: Vec<Action>, _ctx: &HostCtx) -> Result<Vec<Got>, Failure> {
        app.renew_tokens();
        tear_host::parallel_round(app, actions, |app, a| Ok(perform(app, a)))
    }

    // Only the count: reading every page's size here would settle what the actions should
    // reach in either order.
    fn observe(&self, app: &Shelf, _ctx: &HostCtx) -> Option<Value> {
        let tokens: Vec<bool> = app.tokens.lock().unwrap().iter().map(|t| t.is_cancelled()).collect();
        Some(json!({ "pages": app.docs.iter().map(Document::page_count).collect::<Vec<_>>(), "tokens_cancelled": tokens }))
    }

    fn close(&self, app: Shelf, _ctx: &HostCtx) {
        let dir = app.dir.clone();
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Each document's page count, as a fresh copy of its bytes has it.
#[derive(Serialize)]
pub struct State {
    pub pages: Vec<usize>,
}

pub struct ReadingTest;

impl Test for ReadingTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "reading".into(),
            description: Some("Reading one shared document from several threads: sizes, text, search, outline, selection, renders, cancels".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            concurrency: Some(3),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ShelfHost)
    }

    fn state(&self) -> State {
        State { pages: documents().iter().map(|(_, bytes)| Document::from_bytes(bytes.clone(), None).map_or(0, |d| d.page_count())).collect() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let mut c = Vec::new();
        for (d, &n) in w.state.pages.iter().enumerate() {
            // The written fixture is what the apps read; the figures (zoomed tiles) and the long one
            // (text let go) often; the rest now and then.
            let w = match d {
                0 => 4,
                2 | 3 => 2,
                _ => 1,
            };
            let doc = || ("doc", g::constant(d));
            let q = || ("query", g::int(0, QUERIES.len() as i64 - 1));
            let o = || ("opts", g::int(0, 3));
            c.push(Choice::generated("page-sizes", variant("PageSizes", vec![doc()])).weight(w));
            c.push(Choice::generated("outline", variant("Outline", vec![doc()])).weight(w));
            c.push(Choice::generated("trim", variant("Trim", vec![doc()])).weight(w));
            c.push(Choice::generated("budget", variant("Budget", vec![doc(), ("budget", g::int(0, BUDGETS.len() as i64 - 1))])).weight(w));
            c.push(Choice::generated("search", variant("Search", vec![doc(), q(), o(), ("cancel", cancels(true))])).weight(3 * w));
            c.push(Choice::generated("generate", variant("Generate", vec![doc(), ("from", g::int(0, 2)), ("cancel", cancels(false))])).weight(w));
            if n == 0 {
                continue;
            }
            let page = || ("page", g::int(0, n as i64 - 1));
            for v in ["PageSize", "Links", "Text", "Words", "Chars", "Analyze", "Styled", "Annots"] {
                c.push(Choice::generated(v.to_lowercase(), variant(v, vec![doc(), page()])).weight(2 * w));
            }
            c.push(Choice::generated("render", variant("Render", vec![doc(), page(), ("scale", g::int(0, 1)), ("region", g::int(0, 2)), ("into", g::boolean()), ("quick", g::boolean()), ("cancel", cancels(false))])).weight(4 * w));
            c.push(Choice::generated("find", variant("Find", vec![doc(), q(), o(), ("start", g::int(0, n as i64 - 1)), ("outward", g::boolean()), ("cap", g::boolean()), ("cancel", cancels(true))])).weight(5 * w));
            c.push(Choice::generated("find-on-page", variant("FindOnPage", vec![doc(), page(), q(), o()])).weight(2 * w));
        }
        c.push(Choice::generated("select", variant("Select", vec![("sel", g::int(0, SELECTIONS.len() as i64 - 1))])).weight(4));
        // Often enough to land in a round beside a call holding the same token.
        c.push(Choice::generated("cancel", variant("Cancel", vec![("token", g::int(0, TOKENS as i64 - 1)), ("delay", g::int(0, DELAYS.len() as i64 - 1))])).weight(40));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let a: Action = sent.decode()?;
        if !a.judged() {
            return Ok(());
        }
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        judge(&a, got)
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let shown = w.snapshot(HOST).map(|s| s["pages"].clone()).unwrap_or_default();
        for (d, n) in w.state.pages.iter().enumerate() {
            expect_eq!(&format!("page-count-{d}"), &shown[d], &json!(n));
        }
        Ok(())
    }
}

const CJK_HOST: &str = "cjk-fallback";
const CJK_BUG: &str = "cjk-type0-standard-hijack";

fn cjk_fallback_pdf(
    base_font: &str,
    subtype: &str,
    encoding: &str,
    ordering: &str,
    hex_text: &str,
    to_unicode: Option<&[(u16, char)]>,
    invisible: bool,
) -> Vec<u8> {
    let tu_ref = to_unicode.map(|_| " /ToUnicode 10 0 R").unwrap_or("");
    let tr = if invisible { " 3 Tr" } else { "" };
    let page_body = format!("0 g BT{tr} /F1 24 Tf 1 0 0 1 20 100 Tm <{hex_text}> Tj ET");
    let ap_body = format!("0 g BT{tr} /FC 24 Tf 1 0 0 1 0 10 Tm <{hex_text}> Tj ET");
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R /Annots [8 0 R] >>".to_string(),
        format!("<< /Type /Font /Subtype /Type0 /BaseFont /{base_font} /Encoding /{encoding} /DescendantFonts [5 0 R]{tu_ref} >>"),
        format!("<< /Type /Font /Subtype /{subtype} /BaseFont /{base_font} /CIDSystemInfo << /Registry (Adobe) /Ordering ({ordering}) /Supplement 5 >> /FontDescriptor 6 0 R /DW 1000 >>"),
        format!("<< /Type /FontDescriptor /FontName /{base_font} /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>"),
        stream(&page_body),
        "<< /Type /Annot /Subtype /FreeText /F 4 /Rect [220 90 380 140] /BS << /W 0 >> /DA (/FC 24 Tf 0 g) /AP << /N 9 0 R >> >>".to_string(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 160 50] /Resources << /Font << /FC 4 0 R >> >> /Length {} >>\nstream\n{ap_body}\nendstream", ap_body.len()),
    ];
    if let Some(entries) = to_unicode {
        let rows: String = entries.iter().map(|&(c, ch)| format!("<{c:04X}> <{:04X}>\n", ch as u32)).collect();
        let cmap = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def /CMapType 2 def\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n{} beginbfchar\n{rows}endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end",
            entries.len()
        );
        objs.push(stream(&cmap));
    }
    common::pdf(&objs)
}

fn region_inked(bmp: &reader_core::Bitmap, x0: u32, x1: u32) -> bool {
    let x1 = x1.min(bmp.width);
    for y in 0..bmp.height {
        for x in x0..x1 {
            let i = ((y * bmp.width + x) * 4) as usize;
            if bmp.data[i] < 128 || bmp.data[i + 1] < 128 || bmp.data[i + 2] < 128 {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CjkCheckAction;

#[derive(Debug, Clone, Default, Serialize)]
pub struct CjkState;

struct CjkHost;

impl Host for CjkHost {
    type App = bool;
    type Action = CjkCheckAction;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<bool, Failure> {
        Ok(ctx.bug.as_deref() == Some(CJK_BUG))
    }

    fn act(&self, plant: &mut bool, _action: CjkCheckAction, _ctx: &HostCtx) -> Result<Value, Failure> {
        let cancel = CancelToken::new();
        let req = RenderRequest::page(0, 1.0);

        // Issue #688: QBDroidSansFallBack vs QBDroidSanzFallBack (page text + FreeText /AP).
        let sans_doc = common::ok(
            "open-sans",
            Document::from_bytes(
                cjk_fallback_pdf("QBDroidSansFallBack", "CIDFontType0", "UniGB-UTF16-H", "GB1", "4E2D65876D4B8BD5", None, *plant),
                None,
            ),
        )?;
        let sanz_doc = common::ok(
            "open-sanz",
            Document::from_bytes(
                cjk_fallback_pdf("QBDroidSanzFallBack", "CIDFontType0", "UniGB-UTF16-H", "GB1", "4E2D65876D4B8BD5", None, false),
                None,
            ),
        )?;
        let sans_text = common::ok("sans-text", sans_doc.text_page(0))?.text();
        let sanz_text = common::ok("sanz-text", sanz_doc.text_page(0))?.text();
        let sans_bmp = common::ok("sans-render", sans_doc.render(&req, &cancel))?;
        let sanz_bmp = common::ok("sanz-render", sanz_doc.render(&req, &cancel))?;

        let has_zh_cn = reader_core::fonts::covering('中', *b"Hani", Some("zh-CN")).is_some();
        let mut ok_collections = true;
        struct CjkCase<'a> {
            name: &'a str,
            subtype: &'a str,
            enc: &'a str,
            ord: &'a str,
            hex: &'a str,
            tu: Option<&'a [(u16, char)]>,
            probe: char,
            lang: &'a str,
        }
        let cases = [
            CjkCase { name: "NotoSansCJKtc", subtype: "CIDFontType0", enc: "UniCNS-UTF16-H", ord: "CNS1", hex: "9AD4", tu: None, probe: '體', lang: "zh-TW" },
            CjkCase { name: "SourceHanSerifJP", subtype: "CIDFontType0", enc: "UniJIS-UTF16-H", ord: "Japan1", hex: "3042", tu: None, probe: 'あ', lang: "ja" },
            CjkCase { name: "NotoSansMonoCJKkr", subtype: "CIDFontType2", enc: "UniKS-UTF16-H", ord: "Korea1", hex: "D55C", tu: None, probe: '한', lang: "ko" },
            CjkCase { name: "QBDroidSansFallBack", subtype: "CIDFontType2", enc: "Identity-H", ord: "Identity", hex: "00010002", tu: Some(&[(1, '中'), (2, '文')]), probe: '中', lang: "zh-CN" },
        ];
        for c in &cases {
            if reader_core::fonts::covering(c.probe, *b"Hani", Some(c.lang)).is_none() {
                continue;
            }
            let d = common::ok("open-cjk", Document::from_bytes(cjk_fallback_pdf(c.name, c.subtype, c.enc, c.ord, c.hex, c.tu, false), None))?;
            let bmp = common::ok("render-cjk", d.render(&req, &cancel))?;
            if !region_inked(&bmp, 0, 200) || !region_inked(&bmp, 200, 400) {
                ok_collections = false;
            }
        }

        // Non-CJK Latin Type 0 still inks and extracts cleanly.
        let mut latin_ok = true;
        for name in ["Helvetica", "DejaVuSans"] {
            let d = common::ok(
                "open-latin",
                Document::from_bytes(
                    cjk_fallback_pdf(name, "CIDFontType2", "Identity-H", "Identity", "000100020003", Some(&[(1, 'A'), (2, 'B'), (3, '3')]), false),
                    None,
                ),
            )?;
            let t = common::ok("latin-text", d.text_page(0))?.text();
            let bmp = common::ok("latin-render", d.render(&req, &cancel))?;
            if !t.contains("AB3") || !region_inked(&bmp, 0, 200) || !region_inked(&bmp, 200, 400) {
                latin_ok = false;
            }
        }

        Ok(json!({
            "has_zh_cn": has_zh_cn,
            "sans_has_text": sans_text.contains("中文测试"),
            "sanz_has_text": sanz_text.contains("中文测试"),
            "sans_page_ink": region_inked(&sans_bmp, 0, 200),
            "sans_annot_ink": region_inked(&sans_bmp, 200, 400),
            "sans_matches_sanz": sans_bmp.data == sanz_bmp.data,
            "ok_collections": ok_collections,
            "latin_ok": latin_ok,
        }))
    }

    fn observe(&self, _plant: &bool, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({}))
    }

    fn close(&self, _plant: bool, _ctx: &HostCtx) {}
}

pub struct CjkFallbackTest;

impl Test for CjkFallbackTest {
    type State = CjkState;
    type Action = CjkCheckAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "reading-cjk-fallback".into(),
            description: Some("Non-embedded CJK Type 0 fonts whose BaseFont matches standard-14 keywords (Sans/Serif/Mono) render in page text and FreeText /AP".into()),
            max_steps: Some(1),
            bug: Some(CJK_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(CJK_HOST, CjkHost)
    }

    fn state(&self) -> CjkState {
        CjkState
    }

    fn choices(&self, _w: &World<'_, CjkState>) -> Vec<Choice<CjkCheckAction>> {
        vec![Choice::generated("check-cjk-fallback", g::constant(CjkCheckAction))]
    }

    fn act(&self, w: &mut World<'_, CjkState>, action: CjkCheckAction) -> Result<(), Failure> {
        w.send(CJK_HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, CjkState>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        expect_eq!("cjk-sanz-text", &reply["sanz_has_text"], &json!(true));
        expect_eq!("cjk-sans-text", &reply["sans_has_text"], &json!(true));
        expect_eq!("cjk-latin-ok", &reply["latin_ok"], &json!(true));
        expect_eq!("cjk-collections-ink", &reply["ok_collections"], &json!(true));
        if reply["has_zh_cn"].as_bool() == Some(true) {
            expect_eq!("cjk-sans-page-ink", &reply["sans_page_ink"], &json!(true));
            expect_eq!("cjk-sans-annot-ink", &reply["sans_annot_ink"], &json!(true));
            expect_eq!("cjk-sans-matches-sanz", &reply["sans_matches_sanz"], &json!(true));
        }
        Ok(())
    }

    fn check(&self, _w: &World<'_, CjkState>) -> Result<(), Failure> {
        Ok(())
    }
}

const LB_HOST: &str = "search-line-breaks";
const LB_BUG: &str = "line-break-drops-compound-hyphen";

fn unicode_lines_pdf(lines: &[&str]) -> Vec<u8> {
    use std::fmt::Write as _;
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
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 {page_h}] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>"),
        "<< /Type /Font /Subtype /Type0 /BaseFont /TestUnicode /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode /Identity-H >>".into(),
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestUnicode /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /DW 600 >>".into(),
        "<< /Type /FontDescriptor /FontName /TestUnicode /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 >>".into(),
        stream(&content),
    ])
}

/// Queries exercised against the line-break fixture:
/// (query, whole_word, case_sensitive, ignore_diacritics, expected_hits, expected_rects_of_first).
const LB_CASES: [(&str, bool, bool, bool, usize, usize); 20] = [
    ("self", false, false, false, 1, 1),
    ("self-", false, false, false, 1, 1),
    ("self-a", false, false, false, 1, 2),
    ("self-attention", false, false, false, 1, 2),
    ("selfattention", false, false, false, 1, 2),
    ("self", true, false, false, 0, 0),
    ("self-attention", true, false, false, 1, 2),
    ("Self-attention", false, true, false, 0, 0),
    ("self-attention", false, true, false, 1, 2),
    ("-", false, false, false, 3, 1),
    ("-attention", false, false, false, 1, 2),
    ("GPT-4", false, false, false, 1, 2),
    ("GPT- 4", false, false, false, 0, 0),
    ("其余的时候，大概", false, false, false, 1, 2),
    ("\"好\"然后", false, false, false, 1, 2),
    ("덕분에", false, false, false, 1, 2),
    ("덕분 에", false, false, false, 1, 2),
    ("วิจัยไว้ในโฟลเดอร์", false, false, true, 1, 2),
    ("re-sign", false, false, false, 0, 0),
    ("foobar", false, false, false, 0, 0),
];

fn lb_fixture() -> &'static Vec<u8> {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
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
            "They resign and foo",
            "bar and state-",
            "of-the-art.",
        ])
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LbAction {
    Find { case: usize },
    FindOnPage { case: usize },
    Trim,
    Budget { budget: usize },
}

#[derive(Default, Serialize)]
pub struct LbState;

struct LbApp {
    doc: Document,
    bug: bool,
}

struct LbHost;

impl Host for LbHost {
    type App = LbApp;
    type Action = LbAction;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<LbApp, Failure> {
        let doc = common::ok("open-lb", Document::from_bytes(lb_fixture().clone(), None))?;
        Ok(LbApp { doc, bug: ctx.bug.as_deref() == Some(LB_BUG) })
    }

    fn act(&self, app: &mut LbApp, action: LbAction, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            LbAction::Find { case } => {
                let (query, whole_word, case_sensitive, ignore_diacritics, _, _) = LB_CASES[case];
                let opts = SearchOptions { whole_word, case_sensitive, ignore_diacritics, regex: false };
                let q = common::ok("query", Query::new(query, opts))?;
                let req = FindRequest::new(q);
                let mut hits = Vec::new();
                let mut resolve_err = None;
                common::ok(
                    "find",
                    app.doc.find(&req, &CancelToken::new(), |ev| {
                        if let FindEvent::Page(pm) = ev {
                            match app.doc.resolve_matches(pm.page, &pm.matches) {
                                Ok(resolved) => hits.extend(resolved),
                                Err(e) => {
                                    resolve_err = Some(e);
                                    return false;
                                }
                            }
                        }
                        true
                    }),
                )?;
                if let Some(e) = resolve_err {
                    return Err(Failure::assert("resolve", e.to_string()));
                }
                if app.bug && query == "self-attention" {
                    hits.clear();
                }
                let direct = common::ok("text-page", app.doc.text_page(0))?.find(query, opts);
                let first_rects = hits.first().map_or(0, |h| h.rects.len());
                let valid_ranges = hits.iter().all(|h| h.start < h.end && !h.rects.is_empty());
                let matches_direct = hits.len() == direct.len()
                    && hits.iter().zip(&direct).all(|(a, b)| a.start == b.start && a.end == b.end && a.rects.len() == b.rects.len());
                Ok(json!({
                    "count": hits.len(),
                    "first_rects": first_rects,
                    "valid_ranges": valid_ranges,
                    "matches_direct": matches_direct,
                }))
            }
            LbAction::FindOnPage { case } => {
                let (query, whole_word, case_sensitive, ignore_diacritics, _, _) = LB_CASES[case];
                let opts = SearchOptions { whole_word, case_sensitive, ignore_diacritics, regex: false };
                let q = common::ok("query", Query::new(query, opts))?;
                let (n, matches) = common::ok("find-on-page", app.doc.find_on_page(0, &q, 100))?;
                let mut hits = common::ok("resolve", app.doc.resolve_matches(0, &matches))?;
                if app.bug && query == "self-attention" {
                    hits.clear();
                }
                let direct = common::ok("text-page", app.doc.text_page(0))?.find(query, opts);
                let first_rects = hits.first().map_or(0, |h| h.rects.len());
                let valid_ranges = hits.iter().all(|h| h.start < h.end && !h.rects.is_empty());
                let matches_direct = hits.len() == direct.len()
                    && n == hits.len()
                    && hits.iter().zip(&direct).all(|(a, b)| a.start == b.start && a.end == b.end && a.rects.len() == b.rects.len());
                Ok(json!({
                    "count": hits.len(),
                    "first_rects": first_rects,
                    "valid_ranges": valid_ranges,
                    "matches_direct": matches_direct,
                }))
            }
            LbAction::Trim => {
                app.doc.trim_text();
                Ok(Value::Null)
            }
            LbAction::Budget { budget } => {
                app.doc.set_text_index_budget(BUDGETS[budget]);
                Ok(Value::Null)
            }
        }
    }

    fn observe(&self, _app: &LbApp, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({}))
    }

    fn close(&self, _app: LbApp, _ctx: &HostCtx) {}
}

pub struct SearchLineBreaksTest;

impl Test for SearchLineBreaksTest {
    type State = LbState;
    type Action = LbAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "reading-search-line-breaks".into(),
            description: Some("Search across line breaks (hyphenated compounds, CJK punctuation/quotes, Korean, Thai) stays exact under text-index narrowing, trims, and budgets".into()),
            max_steps: Some(18),
            bug: Some(LB_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(LB_HOST, LbHost)
    }

    fn state(&self) -> LbState {
        LbState
    }

    fn choices(&self, _w: &World<'_, LbState>) -> Vec<Choice<LbAction>> {
        let case = || ("case", g::int(0, LB_CASES.len() as i64 - 1));
        vec![
            Choice::generated("find", variant("Find", vec![case()])).weight(8),
            Choice::generated("find-on-page", variant("FindOnPage", vec![case()])).weight(4),
            Choice::generated("trim", g::constant(LbAction::Trim)).weight(1),
            Choice::generated("budget", variant("Budget", vec![("budget", g::int(0, BUDGETS.len() as i64 - 1))])).weight(1),
        ]
    }

    fn act(&self, w: &mut World<'_, LbState>, action: LbAction) -> Result<(), Failure> {
        w.send(LB_HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, LbState>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let a: LbAction = sent.decode()?;
        let case = match a {
            LbAction::Find { case } | LbAction::FindOnPage { case } => case,
            LbAction::Trim | LbAction::Budget { .. } => return Ok(()),
        };
        let (query, _, _, _, want_count, want_rects) = LB_CASES[case];
        expect_eq!(&format!("count:{query}"), &reply["count"], &json!(want_count));
        expect_eq!(&format!("rects:{query}"), &reply["first_rects"], &json!(want_rects));
        expect_eq!(&format!("valid:{query}"), &reply["valid_ranges"], &json!(true));
        expect_eq!(&format!("direct:{query}"), &reply["matches_direct"], &json!(true));
        Ok(())
    }

    fn check(&self, _w: &World<'_, LbState>) -> Result<(), Failure> {
        Ok(())
    }
}

const ACTUAL_TEXT_BUG: &str = "actual-text-ignored";
const ACTUAL_TEXT_HOST: &str = "actual-text";

#[derive(Default, Serialize)]
pub struct ActualTextState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActualTextCheckAction;

struct ActualTextHost;

fn actual_text_ttf(advances: &[u16]) -> Vec<u8> {
    let n = advances.len() as u32;
    let fields = |out: &mut Vec<u8>, values: &[u32], widths: &[usize]| {
        for (v, w) in values.iter().zip(widths) {
            out.extend_from_slice(&v.to_be_bytes()[4 - w..]);
        }
    };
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

fn actual_text_pdf(strip_actual_text: bool) -> Vec<u8> {
    let font = actual_text_ttf(&[500, 600, 300, 300, 0, 500, 500, 500, 500]);
    let cmap = "\
/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Tear-ActualText def /CMapType 2 def\n\
1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
8 beginbfchar\n\
<0001> <0926093E>\n\
<0002> <093E>\n\
<0003> <0940>\n\
<0004> <06460651>\n\
<0005> <062F0651>\n\
<0006> <062C>\n\
<0007> <062A>\n\
<0008> <064A>\n\
endbfchar\n\
endcmap CMapName currentdict /CMap defineresource pop end end";
    let mut content = String::from(
        "BT /F1 16 Tf 20 140 Td \
         /Span << /ActualText <FEFF0926093E> >> BDC <00010002> Tj EMC \
         /Span << /ActualText <FEFF09260940> >> BDC <00010003> Tj EMC ET \
         BT /F1 16 Tf \
         1 0 0 1 20 100 Tm <0008> Tj \
         1 0 0 1 28 100 Tm <0007> Tj \
         /Span << /ActualText <FEFF062F0651> >> BDC 1 0 0 1 36 101 Tm <0004> Tj EMC \
         1 0 0 1 36 100 Tm <0005> Tj \
         1 0 0 1 44 100 Tm <0006> Tj ET \
         BT /F2 12 Tf 20 60 Td /Span << /ActualText (Fake) >> BDC (Confidential) Tj EMC \
         ( ) Tj /Span << /ActualText (S E C R E T) >> BDC (SECRET) Tj EMC ET",
    );
    if strip_actual_text {
        // Planted bug: drop /ActualText keys as if begin_marked_content ignored them.
        content = content.replace("/ActualText", "/IgnoredActualText");
    }
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R /F2 9 0 R >> >> /Contents 10 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+TearShaped /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 8 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+TearShaped /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /W [0 [500 600 300 300 0 500 500 500 500]] /FontDescriptor 6 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /ABCDEF+TearShaped /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>".to_vec(),
        {
            let mut v = format!("<< /Length1 {} /Length {} >>\nstream\n", font.len(), font.len()).into_bytes();
            v.extend_from_slice(&font);
            v.extend_from_slice(b"\nendstream");
            v
        },
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()).into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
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

impl Host for ActualTextHost {
    type App = bool;
    type Action = ActualTextCheckAction;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<bool, Failure> {
        Ok(ctx.bug.as_deref() == Some(ACTUAL_TEXT_BUG))
    }

    fn act(&self, plant: &mut bool, _action: ActualTextCheckAction, _ctx: &HostCtx) -> Result<Value, Failure> {
        let doc = common::ok("open-actual-text", Document::from_bytes(actual_text_pdf(*plant), None))?;
        let tp = common::ok("text-actual-text", doc.text_page(0))?;
        let (tp_styled, _) = common::ok("styled-actual-text", doc.styled_page(0))?;
        let text = tp.text();
        let hindi_hits = tp.find("दादी", SearchOptions::default());
        let arabic_hits = tp.find("جدّتي", SearchOptions::default());
        let secret_hits = tp.find("Confidential", SearchOptions::default());
        let spaced_secret_hits = tp.find("SECRET", SearchOptions::default());
        let spoof_hits = tp.find("Fake", SearchOptions::default());
        Ok(json!({
            "has_hindi": text.contains("दादी"),
            "has_arabic": text.contains("جدّتي"),
            "styled_matches": tp_styled.text() == text,
            "hindi_hits": hindi_hits.len(),
            "arabic_hits": arabic_hits.len(),
            "secret_hits": secret_hits.len(),
            "spaced_secret_hits": spaced_secret_hits.len(),
            "spoof_hits": spoof_hits.len(),
        }))
    }

    fn observe(&self, _plant: &bool, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({}))
    }

    fn close(&self, _plant: bool, _ctx: &HostCtx) {}
}

pub struct ActualTextTest;

impl Test for ActualTextTest {
    type State = ActualTextState;
    type Action = ActualTextCheckAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "reading-actual-text".into(),
            description: Some("Marked-content /ActualText decodes complex-script clusters, deduplicates zero-advance mark pieces, and refuses Latin spoofing".into()),
            max_steps: Some(1),
            bug: Some(ACTUAL_TEXT_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(ACTUAL_TEXT_HOST, ActualTextHost)
    }

    fn state(&self) -> ActualTextState {
        ActualTextState
    }

    fn choices(&self, _w: &World<'_, ActualTextState>) -> Vec<Choice<ActualTextCheckAction>> {
        vec![Choice::generated("check-actual-text", g::constant(ActualTextCheckAction))]
    }

    fn act(&self, w: &mut World<'_, ActualTextState>, action: ActualTextCheckAction) -> Result<(), Failure> {
        w.send(ACTUAL_TEXT_HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ActualTextState>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        expect_eq!("actual-text-hindi", &reply["has_hindi"], &json!(true));
        expect_eq!("actual-text-arabic", &reply["has_arabic"], &json!(true));
        expect_eq!("actual-text-hindi-search", &reply["hindi_hits"], &json!(1));
        expect_eq!("actual-text-arabic-search", &reply["arabic_hits"], &json!(1));
        expect_eq!("actual-text-styled-matches", &reply["styled_matches"], &json!(true));
        expect_eq!("actual-text-secret-preserved", &reply["secret_hits"], &json!(1));
        expect_eq!("actual-text-spaced-secret-preserved", &reply["spaced_secret_hits"], &json!(1));
        expect_eq!("actual-text-spoof-blocked", &reply["spoof_hits"], &json!(0));
        Ok(())
    }

    fn check(&self, _w: &World<'_, ActualTextState>) -> Result<(), Failure> {
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ReadingTest), Box::new(CjkFallbackTest), Box::new(SearchLineBreaksTest), Box::new(ActualTextTest)]
}
