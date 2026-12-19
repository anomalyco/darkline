//! Regression tests for PDF 2.0 `BrotliDecode` streams (#464): image streams with PNG Up (12)
//! and TIFF horizontal (2) predictors, and Brotli-compressed `/Type /XRef` streams.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-2.0\n".to_vec();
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
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1)
            .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// Wraps `data` (1..=65536 bytes) in a valid RFC 7932 Brotli uncompressed meta-block.
fn brotli_uncompressed(data: &[u8]) -> Vec<u8> {
    assert!(!data.is_empty() && data.len() <= 65536);
    let mlen = (data.len() - 1) as u32;
    // WBITS=16 (0, 1 bit), ISLAST=0 (1 bit), MNIBBLES=4 (00, 2 bits), MLEN (16 bits),
    // ISUNCOMPRESSED=1 (1 bit), zero-padded to byte boundary (3 bits) = 24 bits.
    let header = (mlen << 4) | (1 << 20);
    let mut out = Vec::with_capacity(data.len() + 4);
    out.extend_from_slice(&header.to_le_bytes()[..3]);
    out.extend_from_slice(data);
    out.push(0x03); // ISLAST=1, ISLASTEMPTY=1
    out
}

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn render_image(filter: &str, predictor: u8, data: &[u8]) -> Bitmap {
    let image = stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /{filter} \
             /DecodeParms << /Predictor {predictor} /Colors 3 /BitsPerComponent 8 /Columns 2 >>"
        ),
        data,
    );
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
          /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>"
            .to_vec(),
        image,
        stream("", b"q 200 0 0 200 0 0 cm /Im1 Do Q"),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

#[test]
fn brotli_decode_with_png_and_tiff_predictors_matches_flate() {
    // 2x2 RGB quadrants: top-left red, top-right green, bottom-left blue, bottom-right yellow.
    // PNG Up predictor (12): [2, 255, 0, 0, 0, 255, 0, 2, 1, 0, 255, 255, 0, 0]
    let png_flate = [
        120, 156, 99, 250, 207, 192, 192, 240, 159, 129, 137, 145, 225, 63, 144, 5, 0, 29, 33, 4,
        2,
    ];
    let png_brotli = [
        27, 13, 0, 248, 167, 1, 254, 5, 2, 150, 38, 184, 68, 1, 63, 228, 19,
    ];

    // TIFF horizontal predictor (2): [255, 0, 0, 1, 255, 0, 0, 0, 255, 255, 255, 1]
    let tiff_flate = [
        120, 156, 251, 207, 192, 192, 248, 159, 129, 129, 225, 255, 255, 255, 140, 0, 28, 249, 4,
        254,
    ];
    let tiff_brotli = [
        139, 5, 128, 255, 0, 0, 1, 255, 0, 0, 0, 255, 255, 255, 1, 3,
    ];

    for (predictor, flate, brotli) in [
        (12, &png_flate[..], &png_brotli[..]),
        (2, &tiff_flate[..], &tiff_brotli[..]),
    ] {
        let expected = render_image("FlateDecode", predictor, flate);
        let actual = render_image("BrotliDecode", predictor, brotli);
        assert_eq!(actual.data, expected.data, "predictor {predictor}");
        assert_eq!(px(&actual, 50, 50), [255, 0, 0], "red quadrant (predictor {predictor})");
        assert_eq!(px(&actual, 150, 50), [0, 255, 0], "green quadrant (predictor {predictor})");
        assert_eq!(px(&actual, 50, 150), [0, 0, 255], "blue quadrant (predictor {predictor})");
        assert_eq!(px(&actual, 150, 150), [255, 255, 0], "yellow quadrant (predictor {predictor})");
    }
}

#[test]
fn brotli_decode_opens_pdf_with_brotli_xref_stream() {
    let mut out = b"%PDF-2.0\n".to_vec();
    let objs = [
        b"<< /Type /Catalog /Pages 2 0 R >>".as_slice(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".as_slice(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".as_slice(),
    ];
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();

    // XRef entries with /W [1 2 1]: object 0 (free), objects 1..=3, object 4 (xref stream itself).
    let mut raw_xref = Vec::new();
    raw_xref.extend_from_slice(&[0, 0, 0, 255]);
    for off in offs.iter().copied().chain([xref_off]) {
        let off = u16::try_from(off).unwrap();
        raw_xref.push(1);
        raw_xref.extend_from_slice(&off.to_be_bytes());
        raw_xref.push(0);
    }
    let compressed = brotli_uncompressed(&raw_xref);
    let xref_obj = stream(
        "/Type /XRef /Size 5 /W [1 2 1] /Root 1 0 R /Filter /BrotliDecode",
        &compressed,
    );
    out.extend_from_slice(b"4 0 obj\n");
    out.extend_from_slice(&xref_obj);
    out.extend_from_slice(format!("\nendobj\nstartxref\n{xref_off}\n%%EOF\n").as_bytes());

    let doc = Document::from_bytes(out, None).unwrap();
    assert!(doc.repairs().is_empty(), "xref stream decoded without repair: {:?}", doc.repairs());
    assert_eq!(doc.page_count(), 1);
}
