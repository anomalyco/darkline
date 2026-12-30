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

#[test]
fn a_drawn_soft_hyphen_is_found_and_kept_as_a_hyphen() {
    // TeX's fonts map their hyphen to U+00AD: Find missed "high-impact", and replacing another word
    // of its paragraph took its hyphen off the page.
    let mut c = String::new();
    for (y, s) in [
        (640.0, "Seeking high-impact opportunities in fast-growing companies that run Kubernetes"),
        (628.0, "with fifteen years of hands-on engineering across services, tooling and cloud-"),
        (616.0, "native platforms."),
    ] {
        c += &format!("BT /F1 10 Tf 40 {y} Td ({s}) Tj ET\n");
    }
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n1 begincodespacerange <00> <FF> endcodespacerange\n\
                3 beginbfrange <20> <2C> <0020> <2D> <2D> <00AD> <2E> <7E> <002E> endbfrange\nendcmap end end";
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
    ]);
    let (view, mut d) = open(bytes);
    let tp = view.text_page(0).unwrap();
    let find = |q: &str| tp.find(q, reader_core::SearchOptions::default());
    assert_eq!(find("high-impact").len(), 1, "{:?}", tp.text());
    // At a line's end it may still split a word.
    assert_eq!(find("cloudnative").len(), 1, "{:?}", tp.text());

    let h = hit(&view, &d, "Kubernetes");
    let done = replace::replace(&mut d, &view, &[h], "K8s", &CancelToken::new()).unwrap();
    assert_eq!((done.replaced, done.refused.len()), (1, 0), "{:?}", done.refused);
    let mut runs = text::runs(&d, 0).unwrap();
    runs.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]).then(a.rect[0].total_cmp(&b.rect[0])));
    let after = runs.iter().map(|r| r.text.trim()).collect::<Vec<_>>().join(" ");
    for word in ["high-impact", "fast-growing", "hands-on", "K8s"] {
        assert!(after.contains(word), "{word} isn't in {after:?}");
    }
}
