//! Standards conformance reports and accessibility repair, end to end.

use reader_core::{CancelToken, Document};
use reader_ops::Bytes;
use reader_ops::edit::accessibility::{AccessibilityRepairSpec, FigureAltFix, FigureFix};
use reader_ops::edit::content::{self, Operation};
use reader_ops::edit::{self, EditDoc, Op, OpResult, SaveOptions};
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
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn open_edit(bytes: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap()
}

fn standards(bytes: &[u8]) -> StandardsReport {
    let ins = Inspector::open(Arc::new(Bytes::Owned(bytes.to_vec())), None).unwrap();
    ins.standards(&CancelToken::new()).unwrap().unwrap()
}

fn live_standards(doc: &EditDoc) -> StandardsReport {
    let base = doc.engine_document(0).unwrap();
    let live = if doc.has_overlay() {
        base.with_overlay(doc.overlay().unwrap()).unwrap()
    } else {
        base
    };
    let ins = Inspector::from_document(&live).unwrap();
    ins.standards(&CancelToken::new()).unwrap().unwrap()
}

fn check<'a>(r: &'a StandardsReport, id: &str) -> &'a StandardCheck {
    r.checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("missing check {id}"))
}

fn status(r: &StandardsReport, id: &str) -> CheckStatus {
    check(r, id).status
}

/// ISO 32000-1 content-stream state-machine validator:
/// - `BMC`/`BDC`/`EMC` must NEVER appear inside a Path Object (`m`/`l`/`c`/`v`/`y`/`h`/`re`/`W`/`W*`
///   through paint/end-path `S`/`s`/`f`/`F`/`f*`/`B`/`B*`/`b`/`b*`/`n`).
/// - `BMC`/`BDC`/`EMC` must strictly nest with respect to `q`/`Q` (ISO 32000-1 14.6.1).
/// - `BMC`/`BDC`/`EMC` balance must end at 0 with zero underflows.
fn assert_valid_content_stream_nesting(ops: &[Operation]) {
    let mut in_path = false;
    let mut q_depth: usize = 0;
    let mut mc_q_stack: Vec<usize> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        let name = op.operator.as_str();
        match name {
            "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*" => {
                in_path = true;
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                in_path = false;
            }
            "q" => q_depth += 1,
            "Q" => {
                if let Some(&opened_at) = mc_q_stack.last() {
                    assert!(
                        q_depth > opened_at,
                        "op {idx}: Q crossed open BMC/BDC opened at q_depth={opened_at} (current q_depth={q_depth}): {ops:?}"
                    );
                }
                q_depth = q_depth.saturating_sub(1);
            }
            "BMC" | "BDC" => {
                assert!(
                    !in_path,
                    "op {idx}: {name} injected inside an active Path Object (ISO 32000-1 8.2 Figure 9): {ops:?}"
                );
                mc_q_stack.push(q_depth);
            }
            "EMC" => {
                assert!(
                    !in_path,
                    "op {idx}: EMC injected inside an active Path Object: {ops:?}"
                );
                let opened_at = mc_q_stack
                    .pop()
                    .unwrap_or_else(|| panic!("op {idx}: unmatched EMC: {ops:?}"));
                assert_eq!(
                    opened_at, q_depth,
                    "op {idx}: BMC/BDC opened at q_depth={opened_at} closed at q_depth={q_depth} (ISO 32000-1 14.6.1): {ops:?}"
                );
            }
            _ => {}
        }
    }
    assert!(
        mc_q_stack.is_empty(),
        "unclosed BMC/BDC at end of stream: {ops:?}"
    );
}

fn page_ops_from_bytes(bytes: &[u8], page: usize) -> Vec<Operation> {
    let doc = open_edit(bytes);
    let pid = doc.page(page).unwrap();
    let pd = doc.get_dict(pid).unwrap();
    let stream_obj = match doc.resolve(pd.get(b"Contents").unwrap()) {
        reader_ops::pdf::Obj::Stream(s) => s,
        other => panic!("unexpected Contents: {other:?}"),
    };
    let decoded = doc.stream_decoded(&stream_obj).unwrap();
    let (ops, complete) = content::parse_complete(&decoded);
    assert!(complete, "repaired content stream did not parse completely");
    ops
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
    // ISO 14289-1 7.18.3: only page 1 has annotations; page 2 has none.
    assert_eq!(report.pages_bad_tabs, vec![1]);
    assert!(!report.untagged_content_pages.is_empty());
    // ISO 14289-1 7.21.7: WinAnsiEncoding simple font maps to Unicode without /ToUnicode.
    assert_eq!(status(&report, "fonts-tounicode"), CheckStatus::Pass);
    // ISO 14289-1 7.18.5: missing /Contents on Link is Warn, auto-fixable for URI links.
    assert_eq!(status(&report, "links-description"), CheckStatus::Warn);
    assert!(check(&report, "links-description").auto_fixable);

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
    assert_eq!(status(&r, "parent-tree"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-artifacts"), CheckStatus::Pass);
    assert_eq!(status(&r, "links-description"), CheckStatus::Pass);
    assert_valid_content_stream_nesting(&page_ops_from_bytes(&repaired, 0));
    assert_valid_content_stream_nesting(&page_ops_from_bytes(&repaired, 1));

    // Verify /ParentTree root node omits /Limits (ISO 32000-1 7.9.7 Table 37).
    let repaired_doc = open_edit(&repaired);
    let cat = repaired_doc.catalog().unwrap();
    let st_root = repaired_doc.dget(&cat, b"StructTreeRoot").unwrap();
    let st_dict = st_root.as_dict().unwrap();
    let pt_obj = repaired_doc.dget(st_dict, b"ParentTree").unwrap();
    let pt_dict = pt_obj.as_dict().unwrap();
    assert!(
        !pt_dict.has(b"Limits"),
        "ParentTree root node must omit /Limits per ISO 32000-1 Table 37"
    );

    let text = Document::from_bytes(repaired.clone(), None)
        .unwrap()
        .text_page(0)
        .unwrap()
        .text();
    assert!(text.contains("Annual Report Page One"), "{text:?}");

    doc.undo().unwrap();
    let undone = doc.to_bytes(&SaveOptions::default()).unwrap();
    let u = standards(&undone);
    assert!(!u.tagged_marked);
    assert!(!u.has_struct_tree);
    assert!(!u.display_doc_title);
    assert!(u.doc_title.is_none(), "{:?}", u.doc_title);
    assert!(u.catalog_lang.is_none());
    assert_eq!(u.pages_bad_tabs, vec![1]);
    assert!(!u.untagged_content_pages.is_empty());
    assert_eq!(status(&u, "tagged"), CheckStatus::Fail);
    assert_eq!(status(&u, "structure-tree"), CheckStatus::Fail);
    assert_eq!(status(&u, "content-tagged"), CheckStatus::Fail);

    // Deterministic Redo: no clock drift in XMP/Info.
    doc.redo().unwrap();
    let redone = doc.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(repaired, redone, "Redo must be byte-for-byte deterministic");
}

/// A PDF claiming PDF/UA-1 in XMP and marked tagged, while still carrying untagged content,
/// missing /ParentTree, a figure without alternate text and a skipped heading level.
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
    // Missing /ParentTree MUST fail parent-tree!
    assert_eq!(status(&report, "parent-tree"), CheckStatus::Fail);
    // Heading text extracted from MCIDs!
    assert_eq!(report.headings[0].text, "Top Heading");
    assert_eq!(report.headings[1].text, "Sub Heading");
    assert!(report.fail_count >= 4, "{report:?}");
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
    assert_eq!(status(&fixed, "parent-tree"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "figures-alt"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "headings"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "content-artifacts"), CheckStatus::Pass);
    assert_valid_content_stream_nesting(&page_ops_from_bytes(&fixed_bytes, 0));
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

#[test]
fn canonical_word_libreoffice_tagged_pdf_has_zero_false_positives_and_is_not_clobbered() {
    // Canonical tagged PDF:
    // - BT outside BDC...EMC
    // - Named BDC property lists (/MC0, /MC1) via /Resources /Properties
    // - /RoleMap (/Heading1 -> /H1, /Pict -> /Figure)
    // - WinAnsiEncoding without /ToUnicode
    // - Annotation-free page without /Tabs
    // - Internally tagged Form XObject (/Fm1 Do at mc_depth == 0) with its own /StructParents 1
    let page_content = b"BT\n/F1 12 Tf\n/Heading1 /MC0 BDC 72 720 Td (Quarterly Summary) Tj EMC\n/P /MC1 BDC 0 -20 Td (Revenue rose 14 percent.) Tj EMC\nET\n/Fm1 Do";
    let form_content = b"/Pict << /MCID 0 >> BDC 10 10 40 40 re S EMC";
    let xmp = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Quarterly Summary</rdf:li></rdf:Alt></dc:title>\n</rdf:Description>\n</rdf:RDF>\n<?xpacket end=\"w\"?>";
    let pdf = build(&[
        // 1: Catalog
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 7 0 R /Metadata 14 0 R /Lang (en-US) /ViewerPreferences << /DisplayDocTitle true >> >>".to_vec(),
        // 2: Pages
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
        // 3: Page (no /Annots, no /Tabs, /StructParents 0, /Properties /MC0 /MC1, /XObject /Fm1)
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> /Properties << /MC0 << /MCID 0 >> /MC1 << /MCID 1 >> >> /XObject << /Fm1 6 0 R >> >> >>".to_vec(),
        // 4: Page content
        stream("", page_content),
        // 5: Standard font with WinAnsiEncoding and no /ToUnicode
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        // 6: Form XObject with its own /StructParents 1
        stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /StructParents 1", form_content),
        // 7: StructTreeRoot with /RoleMap and /ParentTree
        b"<< /Type /StructTreeRoot /K [8 0 R] /RoleMap << /Heading1 /H1 /Pict /Figure >> /ParentTree 13 0 R /ParentTreeNextKey 2 >>".to_vec(),
        // 8: Document
        b"<< /Type /StructElem /S /Document /P 7 0 R /K [9 0 R 10 0 R 11 0 R] >>".to_vec(),
        // 9: Heading1 (mapped to H1) -> MCID 0
        b"<< /Type /StructElem /S /Heading1 /P 8 0 R /Pg 3 0 R /K 0 >>".to_vec(),
        // 10: P -> MCID 1
        b"<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 1 >>".to_vec(),
        // 11: Pict (mapped to Figure) with /Alt -> MCR pointing to Form XObject 6 0 R MCID 0
        b"<< /Type /StructElem /S /Pict /Alt (Bar chart) /P 8 0 R /Pg 3 0 R /K 12 0 R >>".to_vec(),
        // 12: MCR for Form XObject
        b"<< /Type /MCR /Pg 3 0 R /Stm 6 0 R /MCID 0 >>".to_vec(),
        // 13: ParentTree (0 -> [9 0 R 10 0 R], 1 -> [11 0 R])
        b"<< /Nums [0 [9 0 R 10 0 R] 1 [11 0 R]] >>".to_vec(),
        // 14: XMP
        stream("/Type /Metadata /Subtype /XML", xmp),
    ]);

    let r = standards(&pdf);
    assert_eq!(r.fail_count, 0, "canonical tagged PDF should have 0 fails: {r:?}");
    assert_eq!(status(&r, "fonts-tounicode"), CheckStatus::Pass);
    assert_eq!(status(&r, "page-tab-order"), CheckStatus::NotApplicable);
    assert_eq!(status(&r, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-artifacts"), CheckStatus::Pass);
    assert_eq!(status(&r, "parent-tree"), CheckStatus::Pass);
    assert_eq!(status(&r, "figures-alt"), CheckStatus::Pass);
    assert_eq!(r.headings.len(), 1);
    assert_eq!(r.headings[0].text, "Quarterly Summary");

    // Auto-repair must NOT double-tag BT...ET, must NOT clobber Form XObject or ParentTree key 1!
    let mut doc = open_edit(&pdf);
    let applied = match doc
        .apply(Op::RepairAccessibility {
            spec: AccessibilityRepairSpec {
                auto_fix: true,
                title: None,
                lang: None,
                figures: vec![],
            },
        })
        .unwrap()
    {
        OpResult::Count(n) => n,
        _ => 999,
    };
    assert_eq!(applied, 0, "valid canonical tagged PDF should require 0 auto-fixes");
    let after = standards(&doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(after.fail_count, 0, "{after:?}");
    assert_eq!(after.role_counts, r.role_counts);
}

#[test]
fn content_stream_repair_preserves_path_objects_q_nesting_empty_bt_and_inline_images() {
    // Unbalanced q/Q around BT, empty BT, clipped painted path, pure clip path (re W n),
    // inline image BI..EI, and XObject image Do.
    let mut p1 = Vec::new();
    p1.extend_from_slice(b"BT /F1 12 Tf ET\n");
    p1.extend_from_slice(b"BT q /F1 12 Tf 20 350 Td (Inside q) Tj ET Q\n");
    p1.extend_from_slice(b"10 10 200 200 re W n\n");
    p1.extend_from_slice(b"20 200 80 40 re W S\n");
    p1.extend_from_slice(b"q 40 0 0 30 100 120 cm BI /W 1 /H 1 /CS /G /BPC 8 ID ");
    p1.push(0x80);
    p1.extend_from_slice(b" EI Q\n");
    p1.extend_from_slice(b"q 50 0 0 40 20 60 cm /Im1 Do Q\n");

    let pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>".to_vec(),
        stream("", &p1),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &[128],
        ),
    ]);

    let mut doc = open_edit(&pdf);
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Graphics Test".into()),
            lang: Some("en".into()),
            figures: vec![],
        },
    })
    .unwrap();
    let repaired = doc.to_bytes(&SaveOptions::default()).unwrap();
    let ops = page_ops_from_bytes(&repaired, 0);
    assert_valid_content_stream_nesting(&ops);

    // Pure clip `n` must NOT be preceded by `/Artifact BMC` inside a marked sequence.
    let n_pos = ops.iter().position(|o| o.operator == "n").unwrap();
    let mut mc_depth = 0usize;
    for op in &ops[..n_pos] {
        match op.operator.as_str() {
            "BMC" | "BDC" => mc_depth += 1,
            "EMC" => mc_depth = mc_depth.saturating_sub(1),
            _ => {}
        }
    }
    assert_eq!(mc_depth, 0, "pure clip-only `re W n` must not be wrapped in /Artifact BMC");

    let r = standards(&repaired);
    assert_eq!(status(&r, "content-tagged"), CheckStatus::Pass);
    assert_eq!(status(&r, "content-artifacts"), CheckStatus::Pass);
    // Empty `BT /F1 12 Tf ET` was NOT wrapped, so only 1 <P> exists!
    assert_eq!(r.role_counts.get("P").copied().unwrap_or(0), 1, "{:?}", r.role_counts);
    // Both the inline image BI..EI AND the XObject image /Im1 Do are tagged as <Figure> WITH /BBox!
    assert_eq!(r.figures_total, 2, "{r:?}");
    assert_eq!(r.figures_missing_alt.len(), 2);
    assert_eq!(r.figures_missing_alt[0].bbox, Some([100.0, 120.0, 140.0, 150.0]));
    assert_eq!(r.figures_missing_alt[1].bbox, Some([20.0, 60.0, 70.0, 100.0]));
}

#[test]
fn two_step_live_overlay_guided_figure_alt_and_decorative_with_elem_ref_and_rolemap() {
    let p1 = b"BT /F1 12 Tf 20 350 Td (Page One) Tj ET q 30 0 0 30 20 200 cm /Im1 Do Q q 30 0 0 30 80 200 cm /Im1 Do Q";
    let p2 = b"BT /F1 12 Tf 20 350 Td (Page Two) Tj ET q 30 0 0 30 20 200 cm /Im1 Do Q";
    let pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> /XObject << /Im1 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 7 0 R >> /XObject << /Im1 8 0 R >> >> >>".to_vec(),
        stream("", p1),
        stream("", p2),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &[200],
        ),
    ]);

    let mut doc = open_edit(&pdf);
    // Step 1: Auto-Repair in live EditDoc (new Figure elements are Ref::NEW).
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Two Step".into()),
            lang: Some("en-US".into()),
            figures: vec![],
        },
    })
    .unwrap();

    // Inspect LIVE overlay (elem_ref carries remapped overlay object IDs!).
    let live1 = live_standards(&doc);
    assert_eq!(live1.figures_missing_alt.len(), 3);
    assert_eq!(live1.figures_missing_alt[0].page, 1);
    assert_eq!(live1.figures_missing_alt[0].index, 0);
    assert_eq!(live1.figures_missing_alt[0].display_index, 1);
    assert_eq!(live1.figures_missing_alt[1].page, 1);
    assert_eq!(live1.figures_missing_alt[1].index, 1);
    assert_eq!(live1.figures_missing_alt[1].display_index, 2);
    assert_eq!(live1.figures_missing_alt[2].page, 2);
    assert_eq!(live1.figures_missing_alt[2].index, 0);
    assert_eq!(live1.figures_missing_alt[2].display_index, 1);

    // Step 2: Fix ONLY page 1 figure 0, passing its live overlay elem_ref!
    let f0 = &live1.figures_missing_alt[0];
    assert!(f0.elem_ref.is_some());
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: false,
            title: None,
            lang: None,
            figures: vec![FigureFix {
                page: f0.page - 1,
                index: f0.index,
                elem_ref: f0.elem_ref.clone(),
                fix: FigureAltFix::Text("Company logo".into()),
            }],
        },
    })
    .unwrap();

    // Verify page 1 figure 1 STILL reports index == 1 (per-page ordinal across ALL figures)!
    let live2 = live_standards(&doc);
    assert_eq!(live2.figures_missing_alt.len(), 2);
    assert_eq!(live2.figures_missing_alt[0].page, 1);
    assert_eq!(live2.figures_missing_alt[0].index, 1);
    assert_eq!(live2.figures_missing_alt[0].display_index, 2);

    // Step 3: Fix page 1 figure 1 with Alt text AND mark page 2 figure 0 Decorative, passing live elem_refs!
    let f1 = &live2.figures_missing_alt[0];
    let f2 = &live2.figures_missing_alt[1];
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: false,
            title: None,
            lang: None,
            figures: vec![
                FigureFix {
                    page: f1.page - 1,
                    index: f1.index,
                    elem_ref: f1.elem_ref.clone(),
                    fix: FigureAltFix::Text("Revenue chart".into()),
                },
                FigureFix {
                    page: f2.page - 1,
                    index: f2.index,
                    elem_ref: f2.elem_ref.clone(),
                    fix: FigureAltFix::Decorative,
                },
            ],
        },
    })
    .unwrap();

    let live3 = live_standards(&doc);
    assert!(live3.figures_missing_alt.is_empty(), "{live3:?}");
    assert_eq!(live3.figures_total, 2);
    assert_eq!(status(&live3, "figures-alt"), CheckStatus::Pass);
    assert_eq!(status(&live3, "parent-tree"), CheckStatus::Pass);

    // Step 4: Caller-supplied non-existent figure returns explicit Err (never silent applied = 0).
    let err = doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: false,
            title: None,
            lang: None,
            figures: vec![FigureFix {
                page: 0,
                index: 99,
                elem_ref: None,
                fix: FigureAltFix::Text("Nope".into()),
            }],
        },
    });
    assert!(err.is_err(), "invalid FigureFix must return Err");

    // Step 5: Role-mapped /Pict with named property list /MC2 marked Decorative must rewrite BDC -> /Artifact BMC.
    let role_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R /Lang (en) /ViewerPreferences << /DisplayDocTitle true >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /StructParents 0 /Resources << /Properties << /MC2 << /MCID 2 >> >> >> >>".to_vec(),
        stream("", b"/Pict /MC2 BDC 10 10 20 20 re S EMC"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /StructTreeRoot /K [7 0 R] /RoleMap << /Pict /Figure >> /ParentTree 9 0 R >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Pict /P 7 0 R /Pg 3 0 R /K 2 >>".to_vec(),
        b"<< /Nums [0 [null null 8 0 R]] >>".to_vec(),
    ]);
    let mut rdoc = open_edit(&role_pdf);
    rdoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: false,
            title: None,
            lang: None,
            figures: vec![FigureFix {
                page: 0,
                index: 0,
                elem_ref: None,
                fix: FigureAltFix::Decorative,
            }],
        },
    })
    .unwrap();
    let rrep = standards(&rdoc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(rrep.figures_total, 0);
    assert_eq!(rrep.orphan_mcid_count, 0);
    assert_eq!(status(&rrep, "parent-tree"), CheckStatus::Pass);
    assert_eq!(status(&rrep, "content-artifacts"), CheckStatus::Pass);
}

#[test]
fn cyclic_struct_tree_k_does_not_crash_and_truncated_stream_rolls_back() {
    // Cyclic indirect /K array: `6 0 obj << /Type /StructTreeRoot /K 7 0 R >>`, `7 0 obj [7 0 R]`.
    let cyclic = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", b"BT /F1 12 Tf 20 350 Td (Safe) Tj ET"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /StructTreeRoot /K 7 0 R >>".to_vec(),
        b"[ 7 0 R ]".to_vec(),
    ]);
    let r = standards(&cyclic);
    assert!(r.has_struct_tree);
    let mut doc = open_edit(&cyclic);
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Recovered".into()),
            lang: Some("en".into()),
            figures: vec![],
        },
    })
    .unwrap();
    let fixed = standards(&doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(status(&fixed, "content-tagged"), CheckStatus::Pass);

    // Truncated/unparseable content stream must return Err(Unsupported) without truncating!
    let bad_stream = build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream("", b"BT /F1 12 Tf (unterminated string"),
    ]);
    let mut bdoc = open_edit(&bad_stream);
    let res = bdoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Should Roll Back".into()),
            lang: None,
            figures: vec![],
        },
    });
    assert!(res.is_err(), "incomplete content stream parse must fail atomically");
    assert!(!bdoc.has_overlay(), "failed apply must roll back cleanly");
}

#[test]
fn suspects_invalid_lang_headings_nested_table_lists_xmp_comments_and_existing_xmp_sync() {
    // Existing XMP with XML comment + self-closing <dc:title/> + pdfuaid:part=1,
    // /Info /Title present, /MarkInfo /Suspects true, invalid /Lang,
    // first heading H2, outer table without TH containing inner table with TH,
    // orphan <LI> outside <L>.
    let xmp = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n<!-- <dc:title>Commented Fake</dc:title> -->\n<dc:title/>\n<pdfuaid:part>1</pdfuaid:part>\n</rdf:Description>\n</rdf:RDF>\n<?xpacket end=\"w\"?>";
    let content = b"/H2 << /MCID 0 >> BDC BT /F1 12 Tf 20 350 Td (Starts at H2) Tj ET EMC";
    let mut pdf = build(&[
        // 1: Catalog
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true /Suspects true >> /StructTreeRoot 6 0 R /Metadata 14 0 R /Lang (english_bad!) /ViewerPreferences << /DisplayDocTitle true >> >>".to_vec(),
        // 2: Pages
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        // 3: Page
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        // 4: Content
        stream("", content),
        // 5: Font
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        // 6: StructTreeRoot
        b"<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 13 0 R >>".to_vec(),
        // 7: Document
        b"<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R 9 0 R 12 0 R] >>".to_vec(),
        // 8: H2 (first heading skips H1!)
        b"<< /Type /StructElem /S /H2 /P 7 0 R /Pg 3 0 R /K 0 >>".to_vec(),
        // 9: Outer Table (NO TH of its own, only inner Table 10 has TH 11!)
        b"<< /Type /StructElem /S /Table /P 7 0 R /Pg 3 0 R /K [10 0 R] >>".to_vec(),
        // 10: Inner Table
        b"<< /Type /StructElem /S /Table /P 9 0 R /Pg 3 0 R /K [11 0 R] >>".to_vec(),
        // 11: TH inside Inner Table
        b"<< /Type /StructElem /S /TH /P 10 0 R /Pg 3 0 R >>".to_vec(),
        // 12: Orphan LI directly under Document (not under L!)
        b"<< /Type /StructElem /S /LI /P 7 0 R /Pg 3 0 R >>".to_vec(),
        // 13: ParentTree
        b"<< /Nums [0 [8 0 R]] >>".to_vec(),
        // 14: XMP
        stream("/Type /Metadata /Subtype /XML", xmp),
        // 15: Info dict (referenced via trailer below)
        b"<< /Title (Existing Info Title) >>".to_vec(),
    ]);
    // Patch trailer to add `/Info 15 0 R`.
    let trailer_pos = pdf.windows(7).rposition(|w| w == b"trailer").unwrap();
    let tail = String::from_utf8(pdf[trailer_pos..].to_vec()).unwrap();
    let patched = tail.replace("/Root 1 0 R", "/Root 1 0 R /Info 15 0 R");
    pdf.truncate(trailer_pos);
    pdf.extend_from_slice(patched.as_bytes());

    let r = standards(&pdf);
    assert_eq!(status(&r, "tagged"), CheckStatus::Fail, "Suspects true must fail tagged");
    assert_eq!(status(&r, "document-language"), CheckStatus::Fail, "invalid BCP 47 must fail");
    assert_eq!(status(&r, "headings"), CheckStatus::Fail, "first heading H2 must fail");
    assert_eq!(r.tables_total, 2);
    assert_eq!(r.tables_without_th, 1, "outer table lacks its own TH");
    assert_eq!(status(&r, "tables-headers"), CheckStatus::Fail);
    assert_eq!(status(&r, "lists"), CheckStatus::Fail, "LI outside L must fail");
    assert_eq!(
        status(&r, "xmp-metadata"),
        CheckStatus::Fail,
        "commented/self-closing dc:title must not pass xmp-metadata"
    );
    assert_eq!(r.doc_title.as_deref(), Some("Existing Info Title"));

    // Auto-Repair with title: None must sync existing XMP from /Info /Title (preserving pdfuaid:part),
    // clear /Suspects, and normalize H2 -> H1!
    let mut doc = open_edit(&pdf);
    doc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: None,
            lang: Some("en-US".into()),
            figures: vec![],
        },
    })
    .unwrap();
    let fixed = standards(&doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(status(&fixed, "tagged"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "document-language"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "headings"), CheckStatus::Pass);
    assert_eq!(status(&fixed, "xmp-metadata"), CheckStatus::Pass);
    assert_eq!(fixed.claims.pdfua.as_deref(), Some("PDF/UA-1"));
}

#[test]
fn pdfa_javascript_check_and_live_signed_detection() {
    let xmp = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n<pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance>\n</rdf:Description>\n</rdf:RDF>\n<?xpacket end=\"w\"?>";
    let pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R /OpenAction << /S /JavaScript /JS (app.alert(1);) >> /Perms << /DocMDP 6 0 R >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream("", b""),
        stream("/Type /Metadata /Subtype /XML", xmp),
        b"<< /Type /Sig /Filter /Adobe.PPKLite /ByteRange [0 10 20 30] /Contents <01020304> >>".to_vec(),
    ]);
    let r = standards(&pdf);
    assert_eq!(r.claims.pdfa.as_deref(), Some("2B"));
    assert!(r.signed, "structurally signed DocMDP must set StandardsReport.signed");
    assert!(r.modify_permitted);
    assert_eq!(status(&r, "pdfa-no-encryption"), CheckStatus::Pass);
    assert_eq!(status(&r, "pdfa-no-javascript"), CheckStatus::Fail);
}

#[test]
fn carbon_blockers_oom_cap_form_pt_preservation_decorative_form_mcr_pg_xmp_oc_and_lbl() {
    // 1. Blocker 1: Huge MCID (1_000_000_000) returns Err(Unsupported) instead of OOM.
    let huge_mcid = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", b"/P << /MCID 1000000000 >> BDC BT /F1 12 Tf 20 350 Td (Huge) Tj ET EMC"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /StructTreeRoot /K [7 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /P /P 7 0 R /Pg 3 0 R /K 1000000000 >>".to_vec(),
    ]);
    let mut hdoc = open_edit(&huge_mcid);
    assert!(
        hdoc.apply(Op::RepairAccessibility {
            spec: AccessibilityRepairSpec {
                auto_fix: true,
                title: None,
                lang: None,
                figures: vec![],
            },
        })
        .is_err(),
        "huge MCID must be rejected instead of attempting a multi-GiB ParentTree allocation"
    );

    // 2. Blocker 2 & 3: Partially tagged Form XObject + decorative Form-MCR figure must NOT
    // clobber Form ParentTree slot 0 OR corrupt the page's own MCID 0 (<H1>).
    let page_stream = b"BT /F1 12 Tf /H1 << /MCID 0 >> BDC 20 350 Td (Keep Heading) Tj ET EMC\n/Fm1 Do";
    let form_stream = b"/Figure << /MCID 0 >> BDC 10 10 40 40 re S EMC\nBT /F1 12 Tf 20 100 Td (Untagged Form Text) Tj ET";
    let form_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 7 0 R /Lang (en-US) /ViewerPreferences << /DisplayDocTitle true >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] /Rotate 90 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> >>".to_vec(),
        stream("", page_stream),
        // Standard font with OMITTED /Encoding (Blocker 7.2: must pass fonts-tounicode!).
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /StructParents 1 /Resources << /Font << /F1 5 0 R >> >>", form_stream),
        b"<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 14 0 R /ParentTreeNextKey 2 >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 7 0 R /K [9 0 R 10 0 R 12 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /H1 /P 8 0 R /Pg 3 0 R /K 0 >>".to_vec(),
        // Figure with /Pg ONLY on child MCR (Blocker 4.1: must resolve page == 1, NOT 0!).
        b"<< /Type /StructElem /S /Figure /P 8 0 R /K 11 0 R >>".to_vec(),
        b"<< /Type /MCR /Pg 3 0 R /Stm 6 0 R /MCID 0 >>".to_vec(),
        // Valid <Note><Lbl> (Blocker 7.1: must NOT fail lists!).
        b"<< /Type /StructElem /S /Note /P 8 0 R /Pg 3 0 R /K [13 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Lbl /P 12 0 R /Pg 3 0 R >>".to_vec(),
        b"<< /Nums [0 [9 0 R] 1 [10 0 R]] >>".to_vec(),
    ]);

    let insp = Inspector::open(Arc::new(Bytes::Owned(form_pdf.clone())), None).unwrap();
    // Blocker 9.3: inherited /Pages /Rotate 90 must be reflected in page_facts.
    assert_eq!(insp.page_facts(0).unwrap().rotation, 90);
    let r0 = insp.standards(&CancelToken::new()).unwrap().unwrap();
    assert_eq!(status(&r0, "fonts-tounicode"), CheckStatus::Pass);
    assert_eq!(status(&r0, "lists"), CheckStatus::NotApplicable);
    assert_eq!(r0.figures_missing_alt.len(), 1);
    assert_eq!(r0.figures_missing_alt[0].page, 1, "MCR-only /Pg figure must resolve page 1");
    assert_eq!(status(&r0, "content-tagged"), CheckStatus::Fail);

    // Auto-repair partially tagged Form XObject -> preserves Form ParentTree slot 0!
    let mut fdoc = open_edit(&form_pdf);
    fdoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Form Repair".into()),
            lang: None,
            figures: vec![],
        },
    })
    .unwrap();
    let r1 = standards(&fdoc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(status(&r1, "content-tagged"), CheckStatus::Pass, "{r1:?}");
    assert_eq!(status(&r1, "parent-tree"), CheckStatus::Pass, "{r1:?}");

    // Now mark the Form-MCR Figure Decorative -> must rewrite Form MCID 0, NOT Page MCID 0 (<H1>)!
    let fig = &r1.figures_missing_alt[0];
    fdoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: false,
            title: None,
            lang: None,
            figures: vec![FigureFix {
                page: fig.page - 1,
                index: fig.index,
                elem_ref: fig.elem_ref.clone(),
                fix: FigureAltFix::Decorative,
            }],
        },
    })
    .unwrap();
    let r2 = standards(&fdoc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!(r2.figures_total, 0);
    assert_eq!(status(&r2, "parent-tree"), CheckStatus::Pass, "{r2:?}");
    assert_eq!(status(&r2, "content-artifacts"), CheckStatus::Pass, "{r2:?}");
    assert_eq!(r2.headings.len(), 1);
    assert_eq!(r2.headings[0].text, "Keep Heading", "page MCID 0 heading must remain intact");

    // 3. Blocker 5: Multi-<rdf:Description> XMP where xmlns:dc is only on sibling #2.
    let multi_xmp = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>\n<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:format>application/pdf</dc:format></rdf:Description>\n</rdf:RDF>\n<?xpacket end=\"w\"?>";
    let mut xmp_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream("", b""),
        stream("/Type /Metadata /Subtype /XML", multi_xmp),
        b"<< /Title (Multi Desc Title) >>".to_vec(),
    ]);
    let tpos = xmp_pdf.windows(7).rposition(|w| w == b"trailer").unwrap();
    let tail = String::from_utf8(xmp_pdf[tpos..].to_vec()).unwrap();
    xmp_pdf.truncate(tpos);
    xmp_pdf.extend_from_slice(tail.replace("/Root 1 0 R", "/Root 1 0 R /Info 6 0 R").as_bytes());
    let mut xdoc = open_edit(&xmp_pdf);
    xdoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: None,
            lang: Some("en-US".into()),
            figures: vec![],
        },
    })
    .unwrap();
    let xsaved = xdoc.to_bytes(&SaveOptions::default()).unwrap();
    let xrep = standards(&xsaved);
    assert_eq!(status(&xrep, "xmp-metadata"), CheckStatus::Pass);
    assert_eq!(xrep.claims.pdfa.as_deref(), Some("2B"));
    // Verify the first <rdf:Description> tag declares xmlns:dc so XML is well-formed!
    let xdoc2 = open_edit(&xsaved);
    let xcat = xdoc2.catalog().unwrap();
    let xstm = match xdoc2.resolve(xcat.get(b"Metadata").unwrap()) {
        reader_ops::pdf::Obj::Stream(s) => s,
        _ => panic!("missing Metadata"),
    };
    let xstr = String::from_utf8(xdoc2.stream_decoded(&xstm).unwrap()).unwrap();
    let d1_start = xstr.find("<rdf:Description").unwrap();
    let d1_end = d1_start + xstr[d1_start..].find('>').unwrap();
    assert!(
        xstr[d1_start..d1_end].contains("xmlns:dc="),
        "first rdf:Description must declare xmlns:dc when dc:title is inserted into it: {xstr}"
    );

    // 4. Blocker 6: Untagged text inside /OC layer + interleaved path color op `re 0.5 g f`.
    let oc_and_path = b"/OC /L1 BDC\nBT /F1 12 Tf 20 350 Td (Layer Text) Tj ET\n0 0 100 100 re 0.5 g f\nEMC";
    let oc_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", oc_and_path),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    let mut odoc = open_edit(&oc_pdf);
    odoc.apply(Op::RepairAccessibility {
        spec: AccessibilityRepairSpec {
            auto_fix: true,
            title: Some("Layer Doc".into()),
            lang: Some("en".into()),
            figures: vec![],
        },
    })
    .unwrap();
    let osaved = odoc.to_bytes(&SaveOptions::default()).unwrap();
    let oops = page_ops_from_bytes(&osaved, 0);
    assert_valid_content_stream_nesting(&oops);
    assert!(
        oops.iter()
            .any(|o| o.operator == "BDC" && o.operands.first().and_then(|x| x.as_name()) == Some(b"OC")),
        "balanced /OC BDC layer marker must be preserved"
    );
    let orep = standards(&osaved);
    assert_eq!(status(&orep, "content-tagged"), CheckStatus::Pass, "{orep:?}");
    assert_eq!(status(&orep, "content-artifacts"), CheckStatus::Pass, "{orep:?}");
}

#[test]
fn verapdf_false_positive_regressions_475() {
    // 1. document-language: RFC 3066 primary subtags (1..=8 alpha) pass inspection, invalid tags
    //    fail, while accessibility repair's validate_bcp47 stays strict (2..=3 primary subtag).
    let pdf_with_lang = |lang: &str| {
        build(&[
            format!("<< /Type /Catalog /Pages 2 0 R /Lang ({lang}) >>").into_bytes(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
            stream("", b""),
        ])
    };
    for tag in ["portugue-pt", "p-pt", "portugue", "p", "en-US"] {
        let r = standards(&pdf_with_lang(tag));
        assert_eq!(
            status(&r, "document-language"),
            CheckStatus::Pass,
            "RFC 3066 tag {tag:?} must pass"
        );
    }
    for bad in ["portugues-pt", "1-pt", "-pt", "nl-1234abcde", "en_US", " en-US "] {
        let r = standards(&pdf_with_lang(bad));
        assert_eq!(
            status(&r, "document-language"),
            CheckStatus::Fail,
            "invalid tag {bad:?} must fail"
        );
    }
    assert!(!reader_ops::edit::accessibility::validate_bcp47("portugue-pt"));
    assert!(!reader_ops::edit::accessibility::validate_bcp47("p"));
    assert!(reader_ops::edit::accessibility::validate_bcp47("pt-PT"));

    // 2. forms-tooltip: PDF/UA-1 7.18.1-4 exemptions (enclosing Form /Alt via OBJR or ParentTree,
    //    Hidden /F bit 2, /Rect outside /CropBox falling back to /MediaBox) vs failing visible
    //    widget inside CropBox without tooltip.
    let forms_pass_pdf = build(&[
        // 1: Catalog
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 5 0 R >>".to_vec(),
        // 2: Pages
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
        // 3: Page with CropBox smaller than MediaBox and 4 exempt widgets (no /TU on any)
        b"<< /Type /Page /Parent 2 0 R /CropBox [0 0 300 400] /Contents 4 0 R /Tabs /S /Annots [10 0 R 11 0 R 12 0 R 13 0 R] >>".to_vec(),
        // 4: Content
        stream("", b""),
        // 5: StructTreeRoot
        b"<< /Type /StructTreeRoot /K [6 0 R] /ParentTree 9 0 R >>".to_vec(),
        // 6: Document
        b"<< /Type /StructElem /S /Document /P 5 0 R /K [7 0 R] >>".to_vec(),
        // 7: Form with non-empty /Alt linking widget 10 via OBJR
        b"<< /Type /StructElem /S /Form /P 6 0 R /Pg 3 0 R /Alt (Account number) /K << /Type /OBJR /Obj 10 0 R /Pg 3 0 R >> >>".to_vec(),
        // 8: Form with non-empty /Alt reachable via ParentTree only (no OBJR) for widget 11
        b"<< /Type /StructElem /S /Form /P 6 0 R /Pg 3 0 R /Alt (Postal code) >>".to_vec(),
        // 9: ParentTree
        b"<< /Nums [1 7 0 R 2 8 0 R] >>".to_vec(),
        // 10: Widget inside CropBox, exempt via OBJR enclosing Form /Alt
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f1) /F 4 /Rect [10 10 100 30] /StructParent 1 >>".to_vec(),
        // 11: Widget inside CropBox, exempt via StructParent -> ParentTree -> Form /Alt
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f2) /F 4 /Rect [10 40 100 60] /StructParent 2 >>".to_vec(),
        // 12: Widget inside CropBox, exempt via Hidden flag (/F bit 2 = 0x02)
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f3) /F 2 /Rect [10 70 100 90] >>".to_vec(),
        // 13: Visible widget completely outside /CropBox [0 0 300 400] (even though inside MediaBox)
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f4) /F 4 /Rect [400 500 500 520] >>".to_vec(),
    ]);
    let fr_pass = standards(&forms_pass_pdf);
    assert_eq!(fr_pass.forms_total, 4);
    assert_eq!(fr_pass.forms_missing_tu, 0);
    assert_eq!(status(&fr_pass, "forms-tooltip"), CheckStatus::Pass);

    let forms_fail_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 5 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Tabs /S /Annots [9 0 R 10 0 R] >>".to_vec(),
        stream("", b""),
        b"<< /Type /StructTreeRoot /K [6 0 R] /ParentTree 8 0 R >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 5 0 R /K [7 0 R] >>".to_vec(),
        // Empty /Alt () on Form must NOT satisfy tooltip requirement.
        b"<< /Type /StructElem /S /Form /P 6 0 R /Pg 3 0 R /Alt () /K << /Type /OBJR /Obj 9 0 R /Pg 3 0 R >> >>".to_vec(),
        b"<< /Nums [1 7 0 R] >>".to_vec(),
        // 9: Visible widget inside MediaBox (CropBox fallback) with empty Form /Alt
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f1) /F 4 /Rect [10 10 100 30] /StructParent 1 >>".to_vec(),
        // 10: Visible widget partially overlapping MediaBox [0 0 300 400]
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f2) /F 4 /Rect [250 10 350 30] >>".to_vec(),
    ]);
    let fr_fail = standards(&forms_fail_pdf);
    assert_eq!(fr_fail.forms_total, 2);
    assert_eq!(fr_fail.forms_missing_tu, 2);
    assert_eq!(status(&fr_fail, "forms-tooltip"), CheckStatus::Fail);

    // 3. fonts-tounicode: Type0 Identity-H with predefined Adobe CJK collection passes without
    //    /ToUnicode, while Adobe-Identity fails without /ToUnicode.
    let type0_pdf = |registry: &str, ordering: &str| {
        build(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F0 5 0 R >> >> >>".to_vec(),
            stream("", b""),
            b"<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+TestCJK /Encoding /Identity-H /DescendantFonts [6 0 R] >>".to_vec(),
            b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /ABCDEF+TestCJK /CIDSystemInfo 7 0 R /FontDescriptor 8 0 R >>".to_vec(),
            format!("<< /Registry ({registry}) /Ordering ({ordering}) /Supplement 4 >>").into_bytes(),
            b"<< /Type /FontDescriptor /FontName /ABCDEF+TestCJK /FontFile3 9 0 R >>".to_vec(),
            stream("/Subtype /CIDFontType0C", b"cff"),
        ])
    };
    for ordering in ["GB1", "CNS1", "Japan1", "Korea1"] {
        let r = standards(&type0_pdf("Adobe", ordering));
        assert_eq!(
            status(&r, "fonts-tounicode"),
            CheckStatus::Pass,
            "Adobe-{ordering} Type0 Identity-H must pass without /ToUnicode"
        );
    }
    let r_ident = standards(&type0_pdf("Adobe", "Identity"));
    assert_eq!(status(&r_ident, "fonts-tounicode"), CheckStatus::Fail);
    let r_other = standards(&type0_pdf("Custom", "Japan1"));
    assert_eq!(status(&r_other, "fonts-tounicode"), CheckStatus::Fail);

    // 4. figures-alt: present empty /ActualText () passes on <Figure>, empty /Alt () and missing
    //    both still fail; <Link> alt logic remains unchanged (empty /ActualText () still warns);
    //    PDF/UA-2 claim surfaces PDF/UA-2 rule labels.
    let xmp_ua2 = b"<?xpacket begin=\"\xEF\xBB\xBF\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\"><pdfuaid:part>2</pdfuaid:part></rdf:Description></rdf:RDF>\n<?xpacket end=\"w\"?>";
    let fig_actual_empty_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /Metadata 9 0 R /StructTreeRoot 5 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Tabs /S /Annots [10 0 R] >>".to_vec(),
        stream("", b""),
        b"<< /Type /StructTreeRoot /K [6 0 R] /ParentTree 11 0 R >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 5 0 R /K [7 0 R 8 0 R] >>".to_vec(),
        // 7: Figure with present empty /ActualText () -> PASS
        b"<< /Type /StructElem /S /Figure /P 6 0 R /Pg 3 0 R /ActualText () >>".to_vec(),
        // 8: Link with empty /ActualText () -> Link logic untouched, still warns links-description
        b"<< /Type /StructElem /S /Link /P 6 0 R /Pg 3 0 R /ActualText () /K << /Type /OBJR /Obj 10 0 R /Pg 3 0 R >> >>".to_vec(),
        stream("/Type /Metadata /Subtype /XML", xmp_ua2),
        b"<< /Type /Annot /Subtype /Link /Rect [10 10 80 30] /StructParent 1 >>".to_vec(),
        b"<< /Nums [1 8 0 R] >>".to_vec(),
    ]);
    let fig_pass = standards(&fig_actual_empty_pdf);
    assert_eq!(status(&fig_pass, "figures-alt"), CheckStatus::Pass);
    assert!(fig_pass.figures_missing_alt.is_empty());
    assert_eq!(fig_pass.links_missing_desc, 1);
    assert_eq!(status(&fig_pass, "links-description"), CheckStatus::Warn);
    let fig_check = fig_pass.checks.iter().find(|c| c.id == "figures-alt").unwrap();
    assert_eq!(fig_check.rule, "PDF/UA-2 8.2.5.28.2");

    let fig_empty_alt_pdf = build(&[
        b"<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 5 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream("", b""),
        b"<< /Type /StructTreeRoot /K [6 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /Document /P 5 0 R /K [7 0 R 8 0 R] >>".to_vec(),
        // 7: Figure with empty /Alt () -> MUST FAIL
        b"<< /Type /StructElem /S /Figure /P 6 0 R /Pg 3 0 R /Alt () >>".to_vec(),
        // 8: Figure with neither /Alt nor /ActualText -> MUST FAIL
        b"<< /Type /StructElem /S /Figure /P 6 0 R /Pg 3 0 R >>".to_vec(),
    ]);
    let fig_fail = standards(&fig_empty_alt_pdf);
    assert_eq!(fig_fail.figures_total, 2);
    assert_eq!(fig_fail.figures_missing_alt.len(), 2);
    assert_eq!(status(&fig_fail, "figures-alt"), CheckStatus::Fail);
}

#[test]
fn language_follows_text_not_containers_or_neighbouring_spans() {
    let inspect = |tail: &str, label: &str| {
        standards(&build(&[
            b"<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 5 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Properties << /DE << /Lang (de-DE) >> >> >> >>".to_vec(),
            stream("", format!("/P <</MCID 0>> BDC /Span /DE BDC BT (Hallo) Tj ET EMC {tail} EMC /P <</MCID 1>> BDC BT (Hi) Tj ET EMC").as_bytes()),
            b"<< /Type /StructTreeRoot /K 6 0 R >>".to_vec(),
            format!("<< /S /Document /Pg 3 0 R /K [7 0 R 8 0 R] {label} >>").into_bytes(),
            b"<< /S /P /K 0 >>".to_vec(),
            b"<< /S /P /Lang (en) /K 1 >>".to_vec(),
        ]))
    };
    let covered = inspect("/Span <</Lang (fr)>> BDC BT (Salut) Tj ET EMC", "");
    assert_eq!(status(&covered, "document-language"), CheckStatus::Pass);
    assert_eq!(covered.lang_coverage_pct, 100);
    let mixed = inspect("BT (Missing) Tj ET", "");
    assert_eq!(status(&mixed, "document-language"), CheckStatus::Warn);
    assert_eq!(mixed.lang_coverage_pct, 50);
    for key in ["Alt", "ActualText", "E"] {
        assert_eq!(status(&inspect("", &format!("/{key} (Missing)")), "document-language"), CheckStatus::Warn);
    }
}

#[test]
fn ua2_link_text_names_its_own_annotations_but_targets_must_agree() {
    let inspect = |part: u8, second: u8, content: &[u8]| {
        standards(&build(&[
            b"<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 5 0 R /Metadata 9 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [7 0 R 8 0 R] >>".to_vec(),
            stream("", content),
            b"<< /Type /StructTreeRoot /K 6 0 R >>".to_vec(),
            b"<< /S /Link /Pg 3 0 R /K [10 0 R << /Type /OBJR /Obj 7 0 R >> << /Type /OBJR /Obj 8 0 R >>] >>".to_vec(),
            b"<< /Subtype /Link /SD [6 0 R /Fit] /Dest [3 0 R /Fit] >>".to_vec(),
            format!("<< /Subtype /Link /A << /S /GoTo /SD [{second} 0 R /Fit] >> >>").into_bytes(),
            stream("/Type /Metadata /Subtype /XML", format!("<pdfuaid:part>{part}</pdfuaid:part>").as_bytes()),
            b"<< /Type /StructElem /S /Reference /P 6 0 R /K 0 >>".to_vec(),
        ]))
    };
    let text = b"/Link <</MCID 0>> BDC BT [<000100020003>] TJ ET EMC";
    let pass = inspect(2, 6, text);
    assert_eq!(status(&pass, "links-description"), CheckStatus::Pass);
    assert_eq!(status(&pass, "links-structure"), CheckStatus::Pass);
    assert_eq!(pass.links_missing_desc, 0);
    assert_eq!(status(&inspect(2, 5, text), "links-structure"), CheckStatus::Fail);
    assert_eq!(status(&inspect(1, 6, text), "links-description"), CheckStatus::Warn);
    assert_eq!(status(&inspect(2, 6, b"/Link <</MCID 0>> BDC 0 0 5 5 re f EMC"), "links-description"), CheckStatus::Warn);
}
