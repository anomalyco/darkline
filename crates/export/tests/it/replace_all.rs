//! A real bug's guard: Replace all counted a match on the birthday card's "Love, the family" as
//! refused ("Replaced 7 · 1 not replaced"), because the card's signature "xx Sam" is set on the
//! same band 28 pt to the right (2.2 em of the 13 pt face) and a different length was taken to
//! spoil a line it continues. Another run that far along the line is another thing; only one that
//! continues the words, or one the new text would actually reach, must be refused.

use reader_core::{CancelToken, Document};
use reader_ops::Bytes;
use reader_ops::edit::text;
use reader_ops::edit::EditDoc;
use reader_ops::pdf::Source;
use reader_export::replace::{self, Match, Refused};
use std::sync::Arc;

/// A PDF from object bodies (each without `N 0 obj`).
fn pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// The card's line: "Love, the " and "family" in Helvetica-Bold 13, and `beside` (a font and a
/// text) to the right of "family", everything on one baseline as the card sets it.
fn card(beside: &[(&str, &str, f64, f64)]) -> Vec<u8> {
    let mut c = String::new();
    for (font, t, size, x) in [("F1", "Love, the ", 13.0, 272.5), ("F1", "family", 13.0, 334.0)].iter().copied().chain(beside.iter().copied()) {
        let t = t.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        c += &format!("BT /{font} {size} Tf {x} 380.07 Td ({t}) Tj ET\n");
    }
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".into(),
    ])
}

/// The page opened for reading and for editing.
fn open(bytes: Vec<u8>) -> (Document, EditDoc) {
    let view = Document::from_bytes(bytes.clone(), None).unwrap();
    let source = Source::open(Arc::new(Bytes::Owned(bytes)), None, 0).unwrap();
    (view, EditDoc::open(Arc::new(source)))
}

/// A hit for `query` on the page, its rectangle the one run it's in (or the runs it spans).
fn hit(view: &Document, d: &EditDoc, query: &str) -> Match {
    let tp = view.text_page(0).unwrap();
    let all = tp.text_range(0..tp.chars.len());
    let start = all.find(query).expect("the page says it");
    let runs = text::runs(d, 0).unwrap();
    let rect = runs
        .iter()
        .filter(|r| r.text.contains(query) || (query.contains(r.text.trim_end()) && !r.text.trim().is_empty()))
        .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, r| [b[0].min(r.rect[0]), b[1].min(r.rect[1]), b[2].max(r.rect[2]), b[3].max(r.rect[3])]);
    Match { page: 0, start, end: start + query.len(), rects: vec![rect] }
}

/// The page's runs' texts, left to right.
fn said(d: &EditDoc) -> Vec<String> {
    let mut runs = text::runs(d, 0).unwrap();
    runs.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
    runs.into_iter().map(|r| r.text).collect()
}

#[test]
fn a_run_beside_the_match_does_not_hold_it_back() {
    // The card's own geometry: "xx Sam" (Courier 11) starts 28.4 pt after "family" ends.
    let (view, mut d) = open(card(&[("F2", "xx Sam", 11.0, 400.0)]));
    let xx = text::runs(&d, 0).unwrap().into_iter().find(|r| r.text == "xx Sam").unwrap().rect;
    let h = hit(&view, &d, "family");
    let done = replace::replace(&mut d, &view, &[h], "company", &CancelToken::new()).unwrap();
    assert_eq!((done.replaced, done.refused.len()), (1, 0), "{:?}", done.refused);
    assert_eq!(said(&d), ["Love, the ", "company", "xx Sam"]);
    // The signature stays exactly where it was, and the wider word stops short of it.
    let after = text::runs(&d, 0).unwrap();
    assert_eq!(after.iter().find(|r| r.text == "xx Sam").unwrap().rect, xx);
    let company = after.iter().find(|r| r.text == "company").unwrap().rect;
    assert!(company[2] < xx[0], "it runs into \"xx Sam\": {company:?} against {xx:?}");
}

#[test]
fn a_run_continuing_the_words_holds_it_back() {
    // "member" 3 pt after "family": the line's next words, so a different length spoils it.
    let (view, mut d) = open(card(&[("F2", "member", 11.0, 374.6)]));
    let h = hit(&view, &d, "family");
    let done = replace::replace(&mut d, &view, &[h], "company", &CancelToken::new()).unwrap();
    assert_eq!(done.replaced, 0);
    assert_eq!(done.refused.len(), 1);
    assert_eq!(done.refused[0].kind, Refused::Layout, "{}", done.refused[0].reason);
    assert_eq!(said(&d), ["Love, the ", "family", "member"]);
}

#[test]
fn a_longer_text_that_would_reach_the_run_beside_it_is_held_back() {
    let (view, mut d) = open(card(&[("F2", "xx Sam", 11.0, 400.0)]));
    let h = hit(&view, &d, "family");
    let done = replace::replace(&mut d, &view, &[h], "relations and all", &CancelToken::new()).unwrap();
    assert_eq!(done.replaced, 0);
    assert_eq!(done.refused[0].kind, Refused::Layout, "{}", done.refused[0].reason);
    assert_eq!(said(&d), ["Love, the ", "family", "xx Sam"]);
}

#[test]
fn a_longer_text_that_would_overprint_a_further_run_is_held_back() {
    // "xx Sam" 4.5 em along the line: no longer the line's next words, but the text still reaches it.
    let (view, mut d) = open(card(&[("F2", "xx Sam", 11.0, 430.0)]));
    let h = hit(&view, &d, "family");
    let done = replace::replace(&mut d, &view, &[h], "relations and all of them", &CancelToken::new()).unwrap();
    assert_eq!(done.replaced, 0);
    assert_eq!(done.refused[0].kind, Refused::Layout, "{}", done.refused[0].reason);
    assert_eq!(said(&d), ["Love, the ", "family", "xx Sam"]);
}

#[test]
fn a_match_over_two_runs_is_still_refused_as_styles() {
    let (view, mut d) = open(card(&[("F2", "xx Sam", 11.0, 400.0)]));
    let h = hit(&view, &d, "Love, the family");
    let done = replace::replace(&mut d, &view, &[h], "Love, the company", &CancelToken::new()).unwrap();
    assert_eq!(done.replaced, 0);
    assert_eq!(done.refused[0].kind, Refused::Styles, "{}", done.refused[0].reason);
    assert_eq!(said(&d), ["Love, the ", "family", "xx Sam"]);
}

#[test]
fn paired_label_percentage_hull_does_not_shadow_paragraph_below() {
    let mut c = String::new();
    for (x, y, s) in [
        (40.0, 640.0, "Company B"),
        (40.0, 628.0, "Company B makes household appliances and supplies independent retailers"),
        (40.0, 616.0, "across the country and distributes spare parts nationwide through many"),
        (40.0, 604.0, "partner stores."),
        (408.0, 640.0, "4%"),
    ] {
        c += &format!("BT /F1 10 Tf {x} {y} Td ({s}) Tj ET\n");
    }
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{c}endstream", c.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ]);
    let (view, mut d) = open(bytes);
    let h = hit(&view, &d, "retailers\nacross");
    let done = replace::replace(&mut d, &view, &[h], "shops across", &CancelToken::new()).unwrap();
    assert_eq!(done.replaced, 1, "refused: {:?}", done.refused);
    assert!(done.refused.is_empty(), "{:?}", done.refused);
}

/// Build a TeX-like PDF whose Helvetica font maps ASCII '-' (0x2D) to U+00AD in /ToUnicode.
fn tex_soft_hyphen_pdf(lines: &[(f64, &str)], extra_font_entries: &str) -> Vec<u8> {
    let mut c = String::new();
    for (y, s) in lines {
        let s = s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        c += &format!("BT /F1 10 Tf 40 {y} Td ({s}) Tj ET\n");
    }
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n1 begincodespacerange <00> <FF> endcodespacerange\n\
                3 beginbfrange <20> <2C> <0020> <2D> <2D> <00AD> <2E> <7E> <002E> endbfrange\nendcmap end end";
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{c}endstream", c.len()),
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R {extra_font_entries} >>"),
        format!("<< /Length {} >>\nstream\n{cmap}endstream", cmap.len()),
    ])
}

fn search_hits(view: &Document, query: &str) -> Vec<Match> {
    let tp = view.text_page(0).unwrap();
    tp.find(query, reader_core::SearchOptions::default())
        .into_iter()
        .map(|h| {
            let rects = tp.range_rects(h.start..h.end).into_iter().map(|r| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]).collect();
            Match { page: 0, start: h.start, end: h.end, rects }
        })
        .collect()
}

#[test]
fn drawn_soft_hyphen_find_replace_and_export_round_trip() {
    // 1. Direct #1134 repro: Find finds "high-impact" and "cloudnative", and replacing "Kubernetes"
    //    with "K8s" keeps every mid-line hyphen ("high-impact", "fast-growing", "hands-on").
    let bytes = tex_soft_hyphen_pdf(
        &[
            (640.0, "Seeking high-impact opportunities in fast-growing companies that run Kubernetes"),
            (628.0, "with fifteen years of hands-on engineering across services, tooling and cloud-"),
            (616.0, "native platforms, distributed storage, observability pipelines and modern Front-"),
            (604.0, "End and cloudnative systems."),
        ],
        "",
    );
    let (view, mut d) = open(bytes.clone());
    let tp = view.text_page(0).unwrap();
    assert_eq!(tp.find("high-impact", reader_core::SearchOptions::default()).len(), 1, "{:?}", tp.text());
    let cn_hits = search_hits(&view, "cloudnative");
    assert_eq!(cn_hits.len(), 2, "expected line-wrapped + inline cloudnative hits: {:?}", tp.text());

    let k8s_hits = search_hits(&view, "Kubernetes");
    assert_eq!(k8s_hits.len(), 1);
    let done = replace::replace(&mut d, &view, &k8s_hits, "K8s", &CancelToken::new()).unwrap();
    assert_eq!((done.replaced, done.refused.len()), (1, 0), "{:?}", done.refused);
    let saved = d.to_bytes(&reader_ops::edit::SaveOptions::default()).unwrap();
    let after_doc = Document::from_bytes(saved, None).unwrap();
    let after_text = after_doc.text_page(0).unwrap().text();
    for want in ["high-impact", "fast-growing", "hands-on", "K8s"] {
        assert!(after_text.contains(want), "missing {want:?} in {after_text:?}");
    }

    // 2. Replacing ONLY the second "cloudnative" (after a line-end "cloud-/native") must replace
    //    the second occurrence and leave the first line-end break intact.
    let (view2, mut d2) = open(bytes.clone());
    let done2 = replace::replace(&mut d2, &view2, &[cn_hits[1].clone()], "serverless", &CancelToken::new()).unwrap();
    assert_eq!((done2.replaced, done2.refused.len()), (1, 0), "{:?}", done2.refused);
    let doc2 = Document::from_bytes(d2.to_bytes(&reader_ops::edit::SaveOptions::default()).unwrap(), None).unwrap();
    let tp2 = doc2.text_page(0).unwrap();
    assert_eq!(tp2.find("cloudnative", reader_core::SearchOptions::default()).len(), 1, "first cloudnative was wrongly replaced: {:?}", tp2.text());
    assert_eq!(tp2.find("serverless", reader_core::SearchOptions::default()).len(), 1, "{:?}", tp2.text());

    // 3. Replacing a match spanning line-end "cloud-/native" succeeds without refusal.
    let (view3, mut d3) = open(bytes.clone());
    let done3 = replace::replace(&mut d3, &view3, &[cn_hits[0].clone()], "edge", &CancelToken::new()).unwrap();
    assert_eq!((done3.replaced, done3.refused.len()), (1, 0), "{:?}", done3.refused);
    let doc3 = Document::from_bytes(d3.to_bytes(&reader_ops::edit::SaveOptions::default()).unwrap(), None).unwrap();
    assert_eq!(doc3.text_page(0).unwrap().find("edge", reader_core::SearchOptions::default()).len(), 1);

    // 4. Replacing a match spanning line-end "Front-/End" (uppercase continuation) succeeds.
    let (view4, mut d4) = open(bytes);
    let fe_hits = search_hits(&view4, "Front-End");
    assert_eq!(fe_hits.len(), 1, "{:?}", view4.text_page(0).unwrap().text());
    let done4 = replace::replace(&mut d4, &view4, &fe_hits, "Back-End", &CancelToken::new()).unwrap();
    assert_eq!((done4.replaced, done4.refused.len()), (1, 0), "{:?}", done4.refused);
    let doc4 = Document::from_bytes(d4.to_bytes(&reader_ops::edit::SaveOptions::default()).unwrap(), None).unwrap();
    assert_eq!(doc4.text_page(0).unwrap().find("Back-End", reader_core::SearchOptions::default()).len(), 1);

    // 5. Single-line run ending in drawn U+00AD ("cloud-") replaces cleanly via in_runs.
    let single = tex_soft_hyphen_pdf(&[(640.0, "cloud-")], "");
    let (view5, mut d5) = open(single);
    let tp5 = view5.text_page(0).unwrap();
    let r5 = tp5.range_rects(0..tp5.chars.len())[0];
    let h5 = Match { page: 0, start: 0, end: tp5.chars.len(), rects: vec![[r5.x0 as f64, r5.y0 as f64, r5.x1 as f64, r5.y1 as f64]] };
    let done5 = replace::replace(&mut d5, &view5, &[h5], "edge-", &CancelToken::new()).unwrap();
    assert_eq!((done5.replaced, done5.refused.len()), (1, 0), "{:?}", done5.refused);
    assert_eq!(said(&d5), ["edge-"]);
}

#[test]
fn lines_text_and_markdown_handle_drawn_and_undrawn_soft_hyphens() {
    // Drawn soft hyphens: mid-line compound, line-end compound ("multi-/account" spelled in vocab),
    // line-end non-compound ("cloud-/native"), and non-lowercase / EOF line ends ("Front-/End", "2022 -/2025", "end-").
    let drawn_pdf = tex_soft_hyphen_pdf(
        &[
            (700.0, "We build multi-account front-end tooling and cloud-"),
            (686.0, "native services across multi-"),
            (672.0, "account teams for Front-"),
            (658.0, "End releases in 2022 -"),
            (644.0, "2025 until the end-"),
        ],
        "",
    );
    let doc = Document::from_bytes(drawn_pdf, None).unwrap();
    let vocab = reader_export::Vocabulary::sample(&doc);
    let tp = doc.text_page(0).unwrap();
    let plain = reader_export::lines_text(&tp, &vocab);
    assert!(!plain.contains('\u{00AD}'), "raw U+00AD leaked into lines_text: {plain:?}");
    assert!(plain.contains("front-end"), "{plain:?}");
    assert!(plain.contains("cloudnative"), "{plain:?}");
    assert_eq!(plain.matches("multi-account").count(), 2, "{plain:?}");
    assert!(plain.contains("Front-\nEnd"), "{plain:?}");
    assert!(plain.contains("2022 -\n2025"), "{plain:?}");
    assert!(plain.ends_with("end-"), "{plain:?}");

    let mut md_bytes = Vec::new();
    reader_export::export(&doc, &[0], &reader_export::Options::default(), None, &CancelToken::new(), &mut md_bytes).unwrap();
    let md_text = String::from_utf8(md_bytes).unwrap();
    assert!(!md_text.contains('\u{00AD}'), "raw U+00AD leaked into markdown: {md_text:?}");
    assert!(md_text.contains("front-end"), "{md_text:?}");
    assert!(md_text.contains("cloudnative"), "{md_text:?}");
    assert_eq!(md_text.matches("multi-account").count(), 2, "{md_text:?}");
    assert!(md_text.contains("Front- End"), "{md_text:?}");

    // Undrawn (zero-width) soft hyphens: mid-line ("foo-bar") omitted, and line-end compound
    // ("multi-/account") must NOT insert '-' even when "multi-account" is in vocabulary.
    let widths: String = (32u32..=122).map(|c| if c == 45 { "0" } else { "500" }).collect::<Vec<_>>().join(" ");
    let undrawn_pdf = tex_soft_hyphen_pdf(
        &[
            (700.0, "foo-bar and multi-"),
            (686.0, "account"),
        ],
        &format!("/FirstChar 32 /LastChar 122 /Widths [{widths}]"),
    );
    let udoc = Document::from_bytes(undrawn_pdf, None).unwrap();
    let utp = udoc.text_page(0).unwrap();
    // Use vocab from doc (which contains "multi-account") to prove undrawn U+00AD does NOT emit '-'.
    let uplain = reader_export::lines_text(&utp, &vocab);
    assert!(!uplain.contains('\u{00AD}'), "raw U+00AD leaked: {uplain:?}");
    assert!(uplain.contains("foobar"), "undrawn mid-line U+00AD became '-': {uplain:?}");
    assert!(uplain.contains("multiaccount"), "undrawn line-end U+00AD emitted '-': {uplain:?}");
}
