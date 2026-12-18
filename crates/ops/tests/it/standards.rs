//! Standards conformance reports and accessibility repair, end to end.

use reader_core::{CancelToken, Document};
use reader_ops::Bytes;
use reader_ops::edit::accessibility::{AccessibilityRepairSpec, FigureAltFix, FigureFix};
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use reader_ops::inspect::{CheckStatus, Inspector, StandardCheck, StandardsReport};
use std::sync::Arc;

/// A stream object: `dict` without /Length, and its data.
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// Objects as a PDF, numbered from 1, with a cross-reference table.
fn build(objs: &[Vec<u8>]) -> Vec<u8> {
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

fn open_edit(bytes: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap()
}

fn standards(bytes: &[u8]) -> StandardsReport {
    let ins = Inspector::open(Arc::new(Bytes::Owned(bytes.to_vec())), None).unwrap();
    ins.standards(&CancelToken::new()).unwrap().unwrap()
}

fn check<'a>(r: &'a StandardsReport, id: &str) -> &'a StandardCheck {
    r.checks.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("missing check {id}"))
}

fn status(r: &StandardsReport, id: &str) -> CheckStatus {
    check(r, id).status
}

/// Two untagged pages with text, a painted rectangle, a link and no metadata.
fn untagged_two_pages() -> Vec<u8> {
    let p1 = b"BT /F1 12 Tf 20 350 Td (Annual Report Page One) Tj ET 20 200 80 40 re S";
    let p2 = b"BT /F1 12 Tf 20 350 Td (Page Two Content) Tj ET";
    build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> >> /Annots [8 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 7 0 R >> >> >>".to_vec(),
        stream("", p1),
        stream("", p2),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [20 300 200 320] /P 3 0 R /Border [0 0 0] /A << /S /URI /URI (https://example.com/report) >> >>".to_vec(),
    ])
}

#[test]
fn untagged_pdf_fails_standards_and_auto_repair_fixes_deterministically_with_undo() {
    let base = untagged_two_pages();
    let report = standards(&base);
    assert!(report.elapsed_ms < 100, "standards report took {} ms", report.elapsed_ms);
    for id in [
        "tagged",
        "structure-tree",
        "display-title",
        "document-title",
        "document-language",
        "page-tab-order",
        "content-tagged",
        "content-artifacts",
    ] {
        assert_eq!(status(&report, id), CheckStatus::Fail, "{id}: {report:?}");
    }
    assert!(!report.tagged_marked);
    assert!(!report.has_struct_tree);
    assert!(!report.display_doc_title);
    assert!(report.doc_title.is_none());
    assert!(report.catalog_lang.is_none());
    assert_eq!(report.pages_bad_tabs, vec![1, 2]);
    assert!(!report.untagged_content_pages.is_empty());

    let mut doc = open_edit(&base);
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Annual Report".into()),
            lang: Some("en-US".into()),
            figures: vec![],
        },
    })
    .unwrap();

    let repaired = doc.to_bytes(&SaveOptions::default()).unwrap();
    let r = standards(&repaired);
    assert!(r.tagged_marked && r.has_struct_tree && r.display_doc_title, "{r:?}");
    assert_eq!(r.doc_title.as_deref(), Some("Annual Report"));
    assert_eq!(r.catalog_lang.as_deref(), Some("en-US"));
    assert!(r.pages_bad_tabs.is_empty(), "{:?}", r.pages_bad_tabs);
    assert!(r.untagged_content_pages.is_empty(), "{:?}", r.untagged_content_pages);
    assert_eq!(r.orphan_mcid_count, 0);
    assert_eq!(status(&r, "tagged"), CheckStatus::Pass);
    assert_eq!(status(&r, "structure-tree"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-artifacts"), CheckStatus::Pass);
    let text = Document::from_bytes(repaired, None).unwrap().text_page(0).unwrap().text();
    assert!(text.contains("Annual Report Page One"), "{text:?}");

    doc.undo().unwrap();
    let undone = doc.to_bytes(&SaveOptions::default()).unwrap();
    let u = standards(&undone);
    assert!(!u.tagged_marked);
    assert!(!u.has_struct_tree);
    assert!(!u.display_doc_title);
    assert!(u.doc_title.is_none(), "{:?}", u.doc_title);
    assert!(u.catalog_lang.is_none());
    assert_eq!(u.pages_bad_tabs, vec![1, 2]);
    assert!(!u.untagged_content_pages.is_empty());
    assert_eq!(status(&u, "tagged"), CheckStatus::Fail);
    assert_eq!(status(&u, "structure-tree"), CheckStatus::Fail);
    assert_eq!(status(&u, "content-tagged"), CheckStatus::Fail);
}

/// A PDF claiming PDF/UA-1 in XMP and marked tagged, while still carrying untagged content,
/// a figure without alternate text and a skipped heading level.
fn false_tagged_claim() -> Vec<u8> {
    let content = b"/P << /MCID 0 >> BDC\nBT /F1 12 Tf 20 350 Td (Top Heading) Tj ET\nEMC\n/P << /MCID 1 >> BDC\nBT /F1 12 Tf 20 320 Td (Sub Heading) Tj ET\nEMC\n/Figure << /MCID 2 >> BDC\n20 150 80 60 re S\nEMC\nBT /F1 12 Tf 20 50 Td (Unmarked text) Tj ET\n10 10 20 20 re f";
    let xmp = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\">\n<pdfuaid:part>1</pdfuaid:part>\n</rdf:Description>\n</rdf:RDF>\n<?xpacket end=\"w\"?>";
    build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R /Metadata 11 0 R /Lang (en-US) /ViewerPreferences << /DisplayDocTitle true >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Tabs /S /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /StructTreeRoot /K [7 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R 9 0 R 10 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /H1 /P 7 0 R /Pg 3 0 R /K 0 >>".to_vec(),
        b"<< /Type /StructElem /S /H3 /P 7 0 R /Pg 3 0 R /K 1 >>".to_vec(),
        b"<< /Type /StructElem /S /Figure /P 7 0 R /Pg 3 0 R /K 2 >>".to_vec(),
        stream("/Type /Metadata /Subtype /XML", xmp),
    ])
}

#[test]
fn verapdf_style_false_tagged_claim_catches_unmarked_content_missing_alt_and_skipped_heading() {
    let lying = false_tagged_claim();
    let report = standards(&lying);
    assert_eq!(report.claims.pdfua.as_deref(), Some("PDF/UA-1"));
    assert!(report.tagged_marked && report.has_struct_tree);
    // PDF/UA-1 7.1 unmarked content, 7.3 figure without /Alt, 7.4.2 skipped heading.
    assert!(report.fail_count >= 3, "{report:?}");
    assert!(!report.figures_missing_alt.is_empty(), "{report:?}");
    assert!(report.skipped_heading_count >= 1, "{report:?}");
    assert!(!report.untagged_content_pages.is_empty(), "{report:?}");
    assert_eq!(status(&report, "headings"), CheckStatus::Fail);
    assert_eq!(status(&report, "figures-alt"), CheckStatus::Fail);
    assert_eq!(status(&report, "content-tagged"), CheckStatus::Fail);
    assert_eq!(status(&report, "content-artifacts"), CheckStatus::Fail);

    let mut doc = open_edit(&lying);
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: None,
            lang: None,
            figures: vec![FigureFix {
                page: 0,
                index: 0,
                elem_ref: None,
                fix: FigureAltFix::Text("Sales growth chart".into()),
            }],
        },
    })
    .unwrap();
    let fixed_bytes = doc.to_bytes(&SaveOptions::default()).unwrap();
    let fixed = standards(&fixed_bytes);
    assert!(fixed.figures_missing_alt.is_empty(), "{:?}", fixed.figures_missing_alt);
    assert_eq!(fixed.skipped_heading_count, 0);
    assert!(fixed.untagged_content_pages.is_empty(), "{:?}", fixed.untagged_content_pages);
    assert_eq!(fixed.claims.pdfua.as_deref(), Some("PDF/UA-1"));
    assert!(fixed.claims.pdfa.is_none());
    assert_eq!(status(&fixed, "figures-alt"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "headings"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "content-artifacts"), CheckStatus::Pass);
}

/// A tagged PDF with no catalog /Lang, only /Lang (de-DE) on its structure elements.
fn element_lang_only() -> Vec<u8> {
    let content = b"/P << /MCID 0 >> BDC\nBT /F1 12 Tf 20 350 Td (Deutsch) Tj ET\nEMC";
    build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Tabs /S /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /StructTreeRoot /K [7 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 6 0 R /Lang (de-DE) /K [8 0 R 9 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /P /P 7 0 R /Pg 3 0 R /Lang (de-DE) /K 0 >>".to_vec(),
        b"<< /Type /StructElem /S /P /P 7 0 R /Pg 3 0 R /Lang (de-DE) /K 0 >>".to_vec(),
    ])
}

#[test]
fn element_level_lang_counts_as_covered_without_catalog_lang() {
    let report = standards(&element_lang_only());
    assert!(report.catalog_lang.is_none(), "{:?}", report.catalog_lang);
    assert_eq!(report.lang_coverage_pct, 100, "{report:?}");
    assert_eq!(status(&report, "document-language"), CheckStatus::Pass);
}
