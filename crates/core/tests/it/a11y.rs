//! Portable page semantic accessibility extraction: tagged structure roles and reading order,
//! cached semantics and OCR invalidation, bounds and cycle safety.

use super::cjk_and_jpx::{obj, pdf, stream};
use reader_core::a11y::{SemanticNode, SemanticRole, SemanticSource, MAX_NODES_PER_PAGE, MAX_TEXT_BYTES};
use reader_core::{Document, LinkTarget, OcrLine, OcrPage, OcrWord, Quad, Rect, Size};
use std::sync::Arc;

fn check_tree(nodes: &[SemanticNode], size: Size) {
    for n in nodes {
        let r = n.rect;
        assert!(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite(), "non-finite rect: {n:?}");
        assert!(r.x1 > r.x0 && r.y1 > r.y0, "empty rect: {n:?}");
        assert!(
            r.x0 >= -1.5 && r.y0 >= -1.5 && r.x1 <= size.w + 1.5 && r.y1 <= size.h + 1.5,
            "rect outside page {size:?}: {n:?}"
        );
        check_tree(&n.children, size);
    }
}

fn tagged_pdf() -> Vec<u8> {
    let content = "\
/ChapterTitle <</MCID 0>> BDC
BT /F1 14 Tf 30 150 Td (Main Title) Tj ET
EMC
/BodyText <</MCID 1>> BDC
BT /F1 10 Tf 30 130 Td (Hello paragraph) Tj ET
EMC
/Figure <</MCID 2>> BDC
30 70 40 30 re f
EMC
/Lbl <</MCID 3>> BDC
BT /F1 10 Tf 30 55 Td (1.) Tj ET
EMC
/LBody <</MCID 4>> BDC
BT /F1 10 Tf 45 55 Td (First item) Tj ET
EMC
/TH <</MCID 5>> BDC
BT /F1 10 Tf 150 55 Td (Header) Tj ET
EMC
/TD <</MCID 6>> BDC
BT /F1 10 Tf 150 40 Td (Cell) Tj ET
EMC
/Link <</MCID 7>> BDC
BT /F1 10 Tf 30 35 Td (Visit site) Tj ET
EMC
";
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /CropBox [10 20 290 180] /Rotate 90 /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R /StructParents 0 /Annots [5 0 R] >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        obj("<< /Type /Annot /Subtype /Link /Rect [28 30 100 46] /Contents (Go to site) /A << /S /URI /URI (https://example.com) >> /StructParent 1 >>"),
        stream("", content.as_bytes()),
        obj("<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 21 0 R /RoleMap 22 0 R >>"),
        obj("<< /Type /StructElem /S /Document /P 7 0 R /K [9 0 R 10 0 R 11 0 R 12 0 R 16 0 R 20 0 R] >>"),
        obj("<< /Type /StructElem /S /ChapterTitle /P 8 0 R /Pg 3 0 R /K 0 >>"),
        obj("<< /Type /StructElem /S /BodyText /P 8 0 R /Pg 3 0 R /K 1 >>"),
        obj("<< /Type /StructElem /S /Figure /P 8 0 R /Pg 3 0 R /Alt (A red square) /A << /O /Layout /BBox [30 70 70 100] >> >>"),
        obj("<< /Type /StructElem /S /L /P 8 0 R /K [13 0 R] >>"),
        obj("<< /Type /StructElem /S /LI /P 12 0 R /K [14 0 R 15 0 R] >>"),
        obj("<< /Type /StructElem /S /Lbl /P 13 0 R /Pg 3 0 R /K 3 >>"),
        obj("<< /Type /StructElem /S /LBody /P 13 0 R /Pg 3 0 R /K 4 >>"),
        obj("<< /Type /StructElem /S /Table /P 8 0 R /K [17 0 R] >>"),
        obj("<< /Type /StructElem /S /TR /P 16 0 R /K [18 0 R 19 0 R] >>"),
        obj("<< /Type /StructElem /S /TH /P 17 0 R /Pg 3 0 R /K 5 >>"),
        obj("<< /Type /StructElem /S /TD /P 17 0 R /Pg 3 0 R /K 6 >>"),
        obj("<< /Type /StructElem /S /Link /P 8 0 R /Pg 3 0 R /K [<< /Type /OBJR /Pg 3 0 R /Obj 5 0 R >> 7] >>"),
        obj("<< /Nums [0 [9 0 R 10 0 R null 14 0 R 15 0 R 18 0 R 19 0 R 20 0 R] 1 20 0 R] >>"),
        obj("<< /ChapterTitle /H1 /BodyText /P >>"),
    ];
    pdf(&objs)
}

#[test]
fn a11y_tagged_roles_reading_order_bounds_and_link() {
    let doc = Document::from_bytes(tagged_pdf(), None).unwrap();
    let size = doc.page_size(0).unwrap();
    assert!((size.w - 160.0).abs() < 0.5 && (size.h - 280.0).abs() < 0.5, "rotated crop size: {size:?}");
    let sem = doc.page_semantics(0).unwrap();
    assert_eq!(sem.page, 0);
    assert_eq!(sem.source, SemanticSource::Tagged);
    assert!(!sem.truncated);
    assert_eq!(sem.links.len(), 1);
    check_tree(&sem.nodes, size);

    let roles: Vec<SemanticRole> = sem.nodes.iter().map(|n| n.role).collect();
    assert_eq!(
        roles,
        vec![
            SemanticRole::Heading { level: 1 },
            SemanticRole::Paragraph,
            SemanticRole::Figure,
            SemanticRole::List,
            SemanticRole::Table,
            SemanticRole::Link,
        ]
    );
    assert_eq!(sem.nodes[0].label.as_deref(), Some("Main Title"));
    assert_eq!(sem.nodes[1].label.as_deref(), Some("Hello paragraph"));
    assert_eq!(sem.nodes[2].label.as_deref(), Some("A red square"));

    let list = &sem.nodes[3];
    assert_eq!(list.children.len(), 1);
    assert_eq!(list.children[0].role, SemanticRole::ListItem);
    assert_eq!(list.children[0].label.as_deref(), Some("1. First item"));

    let table = &sem.nodes[4];
    assert_eq!(table.children.len(), 1);
    let row = &table.children[0];
    assert_eq!(row.role, SemanticRole::Row);
    assert_eq!(
        row.children.iter().map(|c| c.role).collect::<Vec<_>>(),
        vec![SemanticRole::HeaderCell, SemanticRole::DataCell]
    );
    assert_eq!(row.children[0].label.as_deref(), Some("Header"));
    assert_eq!(row.children[1].label.as_deref(), Some("Cell"));

    let link = &sem.nodes[5];
    assert_eq!(link.role, SemanticRole::Link);
    assert_eq!(link.label.as_deref(), Some("Visit site"));
    assert_eq!(link.description.as_deref(), Some("https://example.com"));
    assert_eq!(link.link, Some(0));
    assert!(matches!(sem.links[0].target, LinkTarget::Uri(_)));
}

fn untagged_pdf() -> Vec<u8> {
    let content = "\
BT /F1 10 Tf 20 150 Td (Alpha beta) Tj ET
BT /F1 10 Tf 20 136 Td (gamma delta) Tj ET
BT /F1 10 Tf 20 90 Td (Second paragraph) Tj ET
BT /F1 10 Tf 20 76 Td (continues here) Tj ET
";
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R] >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        stream("", content.as_bytes()),
        obj("<< /Type /Annot /Subtype /Link /Rect [18 132 120 148] /Contents (second line link) /A << /S /URI /URI (https://example.org) >> >>"),
    ];
    pdf(&objs)
}

#[test]
fn a11y_untagged_paragraphs_and_link_overlap() {
    let doc = Document::from_bytes(untagged_pdf(), None).unwrap();
    let size = doc.page_size(0).unwrap();
    let sem = doc.page_semantics(0).unwrap();
    assert_eq!(sem.source, SemanticSource::ReadingOrder);
    assert!(!sem.truncated);
    assert_eq!(sem.links.len(), 1);
    check_tree(&sem.nodes, size);
    let roles: Vec<SemanticRole> = sem.nodes.iter().map(|n| n.role).collect();
    assert_eq!(roles, vec![SemanticRole::Paragraph, SemanticRole::Link, SemanticRole::Paragraph]);
    assert_eq!(sem.nodes[0].label.as_deref(), Some("Alpha beta gamma delta"));
    assert_eq!(sem.nodes[1].label.as_deref(), Some("gamma delta"));
    assert_eq!(sem.nodes[1].description.as_deref(), Some("https://example.org"));
    assert_eq!(sem.nodes[1].link, Some(0));
    assert_eq!(sem.nodes[2].label.as_deref(), Some("Second paragraph continues here"));
}

#[test]
fn a11y_semantics_cache_and_ocr_invalidation() {
    let doc = Document::from_bytes(untagged_pdf(), None).unwrap();
    let a = doc.page_semantics(0).unwrap();
    let b = doc.page_semantics(0).unwrap();
    assert!(Arc::ptr_eq(&a, &b), "unchanged page semantics should hit the cache");
    let before = doc.text_epoch();
    doc.set_ocr(0, OcrPage::default()).unwrap();
    assert!(doc.text_epoch() > before, "set_ocr must bump text_epoch");
    let c = doc.page_semantics(0).unwrap();
    assert!(!Arc::ptr_eq(&a, &c), "set_ocr must invalidate cached page semantics");
    assert_eq!(c.source, SemanticSource::ReadingOrder);
}

fn blank_pdf(w: f32, h: f32) -> Vec<u8> {
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] >>")),
    ];
    pdf(&objs)
}

fn ocr_word(text: &str, rect: Rect) -> OcrWord {
    OcrWord { text: text.to_string(), quad: Quad::from_rect(rect), confidence: 1.0 }
}

#[test]
fn a11y_bounds_truncation_and_cycle_safety() {
    // Cyclic /P chain and cyclic /K tree must terminate and still yield the page's paragraph.
    let cycle_objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /StructParents 0 >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        stream("", b"/P <</MCID 0>> BDC BT /F1 12 Tf 20 100 Td (Loop) Tj ET EMC"),
        obj("<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 9 0 R >>"),
        obj("<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R 7 0 R] >>"),
        obj("<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 0 >>"),
        obj("<< /Nums [0 [8 0 R]] >>"),
    ];
    let cycle_doc = Document::from_bytes(pdf(&cycle_objs), None).unwrap();
    let sem = cycle_doc.page_semantics(0).unwrap();
    assert_eq!(sem.source, SemanticSource::Tagged);
    assert_eq!(sem.nodes.len(), 1);
    assert_eq!(sem.nodes[0].role, SemanticRole::Paragraph);
    assert_eq!(sem.nodes[0].label.as_deref(), Some("Loop"));

    // 600 separate OCR lines exceed MAX_NODES_PER_PAGE: capped, flagged, valid rectangles.
    let mut lines = Vec::new();
    for i in 0..600usize {
        let y = 20.0 + i as f32 * 50.0;
        lines.push(OcrLine { words: vec![ocr_word("A", Rect::new(20.0, y, 30.0, y + 10.0))], ..Default::default() });
    }
    let many = Document::from_bytes(blank_pdf(200.0, 30_050.0), None).unwrap();
    many.set_ocr(0, OcrPage { lines, ..Default::default() }).unwrap();
    let sem = many.page_semantics(0).unwrap();
    assert_eq!(sem.source, SemanticSource::ReadingOrder);
    assert_eq!(sem.nodes.len(), MAX_NODES_PER_PAGE);
    assert!(sem.truncated);
    check_tree(&sem.nodes, many.page_size(0).unwrap());

    // A huge multibyte label is truncated on a UTF-8 character boundary.
    let long = Document::from_bytes(blank_pdf(200.0, 200.0), None).unwrap();
    let text = "€".repeat(3000);
    let lines = vec![OcrLine { words: vec![ocr_word(&text, Rect::new(10.0, 20.0, 190.0, 40.0))], ..Default::default() }];
    long.set_ocr(0, OcrPage { lines, ..Default::default() }).unwrap();
    let sem = long.page_semantics(0).unwrap();
    assert!(sem.truncated);
    let label = sem.nodes.first().and_then(|n| n.label.as_deref()).unwrap_or("x");
    assert!(label.len() <= MAX_TEXT_BYTES);
    assert!(label.len().is_multiple_of(3) && label.len() > MAX_TEXT_BYTES - 3, "label length {}", label.len());
}

#[test]
fn a11y_figure_does_not_leak_from_another_page() {
    // No /ParentTree forces the unindexed walk; the page 2 figure must stay off page 0.
    let content = "BT /F1 10 Tf 20 100 Td (Second page text) Tj ET";
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 6 0 R >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        stream("", b""),
        stream("", content.as_bytes()),
        obj("<< /Type /StructTreeRoot /K [9 0 R] >>"),
        obj("<< /Type /StructElem /S /Document /P 8 0 R /K [10 0 R] >>"),
        obj("<< /Type /StructElem /S /Figure /P 9 0 R /Pg 4 0 R /Alt (Second page figure) /A << /O /Layout /BBox [20 40 80 90] >> >>"),
    ];
    let doc = Document::from_bytes(pdf(&objs), None).unwrap();
    let first = doc.page_semantics(0);
    assert!(
        first.as_ref().map(|s| !s.nodes.iter().any(|n| n.role == SemanticRole::Figure)).unwrap_or(true),
        "figure from page 2 leaked onto page 0: {first:?}"
    );
    let second = doc.page_semantics(1).expect("page 2 semantics");
    assert!(second.nodes.iter().any(|n| n.role == SemanticRole::Figure), "figure missing on its own page: {second:?}");
}

#[test]
fn a11y_tagged_page_keeps_its_indexed_nodes_with_paths_and_untagged_link() {
    let content = "\
/P <</MCID 0>> BDC
BT /F1 10 Tf 30 150 Td (Kept paragraph) Tj ET
EMC
/P <</MCID 1>> BDC
BT /F1 10 Tf 30 100 Td (Ghost paragraph) Tj ET
EMC
10 10 20 20 re f
";
    let objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R] /StructParents 0 >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        stream("", content.as_bytes()),
        obj("<< /Type /Annot /Subtype /Link /Rect [28 30 100 46] /Contents (Untagged link) /A << /S /URI /URI (https://example.org) >> >>"),
        obj("<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 12 0 R >>"),
        obj("<< /Type /StructElem /S /Document /P 7 0 R /K [9 0 R 10 0 R] >>"),
        obj("<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 0 >>"),
        obj("<< /Type /StructElem /S /H1 /P 8 0 R /K [11 0 R] >>"),
        obj("<< /Type /StructElem /S /P /P 10 0 R /Pg 3 0 R /K 1 >>"),
        obj("<< /Nums [0 [9 0 R]] >>"),
    ];
    let doc = Document::from_bytes(pdf(&objs), None).unwrap();
    let sem = doc.page_semantics(0).unwrap();
    assert_eq!(sem.source, SemanticSource::Tagged);
    assert_eq!(
        sem.nodes.iter().map(|n| n.role).collect::<Vec<_>>(),
        vec![SemanticRole::Paragraph, SemanticRole::Link]
    );
    assert_eq!(sem.nodes[0].label.as_deref(), Some("Kept paragraph"));
    assert_eq!(sem.nodes[1].label.as_deref(), Some("Untagged link"));
}
