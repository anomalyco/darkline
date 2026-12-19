//! An encrypted PDF whose xref table is damaged must still report `ErrorKind::Encrypted` when
//! opened without its password, rather than collapsing the fallback error to `InvalidPdf` (#466).

use reader_core::{Document, ErrorKind};

/// Minimal one-page RC4-128 (R 3) encrypted PDF with user password `"test"` and a damaged
/// `startxref` offset so loading goes through `hayro-syntax`'s xref fallback scanner.
const ENCRYPTED_DAMAGED_XREF: &[u8] = b"%PDF-1.7\n\
1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>\nendobj\n\
4 0 obj\n<< /Filter /Standard /V 2 /R 3 /Length 128 /P -3904 \
/O <badad1e86442699427116d3e5d5271bc80a27814fc5e80f815efeef839354c5f> \
/U <b8f12f8ac3fa273d1fdc304e96c8bb0f00000000000000000000000000000000> >>\nendobj\n\
xref\n0 5\n\
0000000000 65535 f\r\n\
0000000009 00000 n\r\n\
0000000058 00000 n\r\n\
0000000115 00000 n\r\n\
0000000187 00000 n\r\n\
trailer\n<< /Size 5 /Root 1 0 R /Encrypt 4 0 R \
/ID [<dc2ebcf4a4ea7bf9b10804ca64a18152> <e2771dfa4da92d8728eeb2fe9be11de3>] >>\n\
startxref\n9\n%%EOF\n";

#[test]
fn encrypted_pdf_with_damaged_xref_reports_encrypted() {
    let err = Document::from_bytes(ENCRYPTED_DAMAGED_XREF.to_vec(), None).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Encrypted);

    let doc = Document::from_bytes(ENCRYPTED_DAMAGED_XREF.to_vec(), Some("test")).unwrap();
    assert_eq!(doc.page_count(), 1);
}
