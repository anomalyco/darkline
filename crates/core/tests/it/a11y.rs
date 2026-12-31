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

#[cfg(feature = "format-epub")]
mod epub {
    use super::*;
    use reader_core::{CancelToken, ReflowOptions};

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn build_epub(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        let entries = std::iter::once(("mimetype", b"application/epub+zip".as_slice()))
            .chain(files.iter().copied());
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let name_len = name.len() as u16;
            let size = data.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        let count = 1u16 + files.len() as u16;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    const CONTAINER_XML: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

    const OPF: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="pub-id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:title>A11y EPUB</dc:title><dc:language>en</dc:language>
<dc:identifier id="pub-id">urn:isbn:a11y</dc:identifier>
</metadata>
<manifest>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
<item id="fig" href="fig.svg" media-type="image/svg+xml"/>
<item id="dec" href="decor.svg" media-type="image/svg+xml"/>
</manifest>
<spine><itemref idref="ch1"/><itemref idref="ch2"/></spine>
</package>"#;

    const CH1: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Chapter One</title></head>
<body>
<h1>Main Heading</h1>
<h3>Third Level Heading</h3>
<p>First paragraph with <a href="https://example.com/page">link text</a> inside.</p>
<figure>
<img src="fig.svg" alt="A small red square" width="60" height="40"/>
<figcaption>Figure caption</figcaption>
</figure>
<img src="decor.svg" alt="" width="20" height="20"/>
<ul><li><p>First item</p></li><li><p>Second item</p></li></ul>
<table><thead><tr><th>Header</th><th>Other</th></tr></thead><tbody><tr><td>Cell one</td><td>Cell two</td></tr></tbody></table>
<h2>Subheading</h2>
<p>Last paragraph text.</p>
</body></html>"#;

    const CH2: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Chapter Two</title></head>
<body>
<img src="decor.svg" alt="" width="20" height="20"/>
</body></html>"#;

    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40"><rect width="60" height="40" fill="#c00"/></svg>"##;

    fn epub_doc() -> Document {
        let bytes = build_epub(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", OPF.as_bytes()),
            ("OEBPS/ch1.xhtml", CH1.as_bytes()),
            ("OEBPS/ch2.xhtml", CH2.as_bytes()),
            ("OEBPS/fig.svg", SVG.as_bytes()),
            ("OEBPS/decor.svg", SVG.as_bytes()),
        ]);
        Document::from_bytes(bytes, None).expect("open in-memory EPUB")
    }

    fn walk(nodes: &[SemanticNode], out: &mut Vec<SemanticNode>) {
        for node in nodes {
            out.push(node.clone());
            walk(&node.children, out);
        }
    }

    #[test]
    fn a11y_epub_structured_semantics_reflow_and_links() {
        let doc = epub_doc();
        let size = doc.page_size(0).unwrap();
        let sem = doc.page_semantics(0).unwrap();
        assert_eq!(sem.page, 0);
        assert_eq!(sem.source, SemanticSource::Tagged);
        check_tree(&sem.nodes, size);
        let mut nodes = Vec::new();
        walk(&sem.nodes, &mut nodes);
        assert!(nodes.len() <= MAX_NODES_PER_PAGE);

        let heading = nodes
            .iter()
            .find(|n| n.role == SemanticRole::Heading { level: 1 })
            .expect("level 1 heading");
        assert_eq!(heading.label.as_deref(), Some("Main Heading"));
        let h3 = nodes
            .iter()
            .find(|n| n.role == SemanticRole::Heading { level: 3 })
            .expect("level 3 heading");
        assert_eq!(h3.label.as_deref(), Some("Third Level Heading"));

        let paragraph = nodes
            .iter()
            .find(|n| n.role == SemanticRole::Paragraph && n.label.as_deref() == Some("First paragraph with link text inside."))
            .expect("first paragraph");
        assert!(heading.rect.y0 <= paragraph.rect.y0, "heading should precede paragraph");

        let figures: Vec<&SemanticNode> = nodes.iter().filter(|n| n.role == SemanticRole::Figure).collect();
        assert_eq!(figures.len(), 1, "only the labelled image is a figure: {figures:?}");
        assert_eq!(figures[0].label.as_deref(), Some("A small red square"));

        let list = nodes.iter().find(|n| n.role == SemanticRole::List).expect("list");
        let items: Vec<&SemanticNode> = list.children.iter().filter(|n| n.role == SemanticRole::ListItem).collect();
        assert_eq!(items.len(), 2, "list items: {items:?}");

        let table = nodes.iter().find(|n| n.role == SemanticRole::Table).expect("table");
        let rows: Vec<&SemanticNode> = table.children.iter().filter(|n| n.role == SemanticRole::Row).collect();
        assert_eq!(rows.len(), 2, "table rows: {rows:?}");
        assert!(
            rows[0].children.iter().all(|c| c.role == SemanticRole::HeaderCell),
            "header row cells: {:?}",
            rows[0].children
        );
        assert!(
            rows[1].children.iter().all(|c| c.role == SemanticRole::DataCell),
            "body row cells: {:?}",
            rows[1].children
        );
        let cell_labels: Vec<Option<&str>> = rows
            .iter()
            .flat_map(|r| r.children.iter())
            .map(|c| c.label.as_deref())
            .collect();
        assert_eq!(cell_labels, vec![Some("Header"), Some("Other"), Some("Cell one"), Some("Cell two")]);

        let link = nodes.iter().find(|n| n.role == SemanticRole::Link).expect("link node");
        let index = link.link.expect("link index") as usize;
        let page_link = sem.links.get(index).expect("link index in bounds");
        assert_eq!(link.label.as_deref(), Some("link text"));
        assert_eq!(link.description.as_deref(), Some("https://example.com/page"));
        assert!(matches!(page_link.target, LinkTarget::Uri(ref uri) if uri == "https://example.com/page"));

        let before_rect = paragraph.rect;
        let opts = ReflowOptions { font_size_pt: 22.0, ..ReflowOptions::default() };
        let reflowed = doc.reflow(&opts, &CancelToken::new()).expect("reflow EPUB");
        let size_after = reflowed.page_size(0).unwrap();
        let sem_after = reflowed.page_semantics(0).unwrap();
        check_tree(&sem_after.nodes, size_after);
        let mut nodes_after = Vec::new();
        walk(&sem_after.nodes, &mut nodes_after);
        let heading_after = nodes_after
            .iter()
            .find(|n| n.role == SemanticRole::Heading { level: 1 })
            .expect("reflowed heading");
        assert_eq!(heading_after.label.as_deref(), Some("Main Heading"));
        let paragraph_after = nodes_after
            .iter()
            .find(|n| n.role == SemanticRole::Paragraph && n.label.as_deref().is_some_and(|s| s.starts_with("First paragraph")))
            .expect("reflowed paragraph");
        assert!(
            reflowed.page_count() > doc.page_count() || heading_after.rect != heading.rect || paragraph_after.rect != before_rect,
            "reflow should change page layout or count"
        );

        let image_only = doc.page_semantics(1).expect("image-only page semantics fallback");
        let size2 = doc.page_size(1).unwrap();
        check_tree(&image_only.nodes, size2);
        assert_eq!(doc.page_count(), 2);
    }

    fn simple_epub(chapter: &str, manifest: &str, extra: &[(&str, &[u8])]) -> Document {
        let opf = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="pub-id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:title>Simple EPUB</dc:title><dc:language>en</dc:language>
<dc:identifier id="pub-id">urn:isbn:simple</dc:identifier>
</metadata>
<manifest>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
{manifest}
</manifest>
<spine><itemref idref="ch1"/></spine>
</package>"#
        );
        let mut files: Vec<(&str, &[u8])> = vec![
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch1.xhtml", chapter.as_bytes()),
        ];
        files.extend_from_slice(extra);
        Document::from_bytes(build_epub(&files), None).expect("open in-memory EPUB")
    }

    #[test]
    fn a11y_epub_hidden_text_excluded_from_semantics() {
        let chapter = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Hidden</title></head>
<body>
<p>Visible text <span style="visibility: hidden">ghost</span> end.</p>
<p style="visibility: hidden">Secret hidden</p>
<p style="color: transparent">Transparent hidden</p>
<table><tr><th>Header</th><td><span style="visibility: hidden">hidden cell</span></td></tr></table>
</body></html>"#;
        let doc = simple_epub(chapter, "", &[]);
        let sem = doc.page_semantics(0).expect("page semantics");
        let mut nodes = Vec::new();
        walk(&sem.nodes, &mut nodes);
        let labels: Vec<&str> = nodes.iter().filter_map(|n| n.label.as_deref()).collect();
        for hidden in ["ghost", "Secret hidden", "Transparent hidden", "hidden cell"] {
            assert!(labels.iter().all(|label| !label.contains(hidden)), "hidden text {hidden:?} leaked into {labels:?}");
        }
        assert!(
            labels.iter().any(|label| label.contains("Visible text")),
            "visible text should remain: {labels:?}"
        );
    }

    #[test]
    fn a11y_epub_multibyte_page_budget_truncation_prunes_empty_nodes() {
        let mut body = String::new();
        for _ in 0..81 {
            body.push_str("<p>");
            for _ in 0..400 {
                body.push('é');
            }
            body.push_str("</p>");
        }
        body.push_str("<p>");
        for _ in 0..367 {
            body.push('é');
        }
        body.push_str("</p>");
        body.push_str(r#"<img src="fig.svg" alt="€" width="10" height="10"/>"#);
        let chapter = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Truncation</title></head>
<body>{body}</body></html>"#
        );
        let manifest = r#"<item id="fig" href="fig.svg" media-type="image/svg+xml"/>"#;
        let doc = simple_epub(&chapter, manifest, &[("OEBPS/fig.svg", SVG.as_bytes())]);
        let opts = ReflowOptions {
            page_width_pt: 2880.0,
            page_height_pt: 4320.0,
            font_size_pt: 6.0,
            line_height: 0.95,
            margin_horizontal_pt: 0.0,
            margin_vertical_pt: 0.0,
            hyphenate: false,
            ..ReflowOptions::default()
        };
        let doc = doc.reflow(&opts, &CancelToken::new()).expect("reflow EPUB");
        assert_eq!(doc.page_count(), 1, "all text and the figure should fit on one page");
        let size = doc.page_size(0).unwrap();
        let sem = doc.page_semantics(0).expect("page semantics");
        check_tree(&sem.nodes, size);
        assert!(sem.truncated, "the page text budget should truncate");
        let mut nodes = Vec::new();
        walk(&sem.nodes, &mut nodes);
        for node in &nodes {
            assert!(!node.label.as_ref().is_some_and(|label| label.trim().is_empty()), "empty label: {node:?}");
            assert!(!(node.label.is_none() && node.children.is_empty()), "empty unlabelled node: {node:?}");
            if node.role == SemanticRole::Figure {
                assert!(node.label.is_some(), "figure must be labelled: {node:?}");
            }
        }
    }

    #[test]
    fn a11y_epub_external_svg_resolves_sibling_image() {
        const WRAP_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40"><image href="dot.svg" x="0" y="0" width="60" height="40"/></svg>"##;
        const DOT_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#c00"/></svg>"##;
        let chapter = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>SVG</title></head>
<body><img src="images/wrap.svg" alt="Wrapped" width="60" height="40"/></body></html>"#;
        let manifest = r#"<item id="wrap" href="images/wrap.svg" media-type="image/svg+xml"/>
<item id="dot" href="images/dot.svg" media-type="image/svg+xml"/>"#;
        let doc = simple_epub(
            chapter,
            manifest,
            &[
                ("OEBPS/images/wrap.svg", WRAP_SVG.as_bytes()),
                ("OEBPS/images/dot.svg", DOT_SVG.as_bytes()),
            ],
        );
        let sem = doc.page_semantics(0).expect("page semantics");
        let mut nodes = Vec::new();
        walk(&sem.nodes, &mut nodes);
        assert!(
            nodes.iter().any(|n| n.role == SemanticRole::Figure && n.label.as_deref() == Some("Wrapped")),
            "wrapped image should be a labelled figure: {nodes:?}"
        );
        let bmp = doc
            .render(&reader_core::RenderRequest::page(0, 1.0), &CancelToken::new())
            .expect("render page");
        let mut red_pixels = 0usize;
        for y in 0..bmp.height {
            for x in 0..bmp.width {
                let i = ((y * bmp.width + x) * 4) as usize;
                let [r, g, b] = [bmp.data[i], bmp.data[i + 1], bmp.data[i + 2]];
                if r > 180 && g < 100 && b < 100 {
                    red_pixels += 1;
                }
            }
        }
        assert!(
            red_pixels > 100,
            "sibling SVG image inside external SVG should render red, got {red_pixels} red pixels"
        );
    }
}

