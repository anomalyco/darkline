//! A text clip (`7 Tr`) whose glyphs produce no outline (spaces, or an unresolvable recursive
//! composite glyph; #465) must still push an empty clip path at `ET` instead of discarding the
//! clip and letting subsequent fills cover the whole page.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn page(content: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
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
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1)
            .as_bytes(),
    );
    out
}

fn render(content: &str) -> Bitmap {
    let doc = Document::from_bytes(page(content), None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

fn center_rgb(b: &Bitmap) -> [u8; 3] {
    let i = (((b.height / 2) * b.width + (b.width / 2)) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

#[test]
fn empty_text_clip_hides_following_fill() {
    // Space glyphs have no outline: `7 Tr` still clips out the subsequent red fill.
    let blank = render("BT /F1 40 Tf 7 Tr (   ) Tj ET 1 0 0 rg 0 0 64 64 re f");
    assert_eq!(center_rgb(&blank), [255, 255, 255]);

    // `Q` pops the empty clip so drawing outside the saved graphics state is unaffected.
    let restored =
        render("q BT /F1 40 Tf 7 Tr (   ) Tj ET 1 0 0 rg 0 0 64 64 re f Q 0 0 1 rg 0 0 64 64 re f");
    assert_eq!(center_rgb(&restored), [0, 0, 255]);

    // A text object with `7 Tr` that shows no text does not install a clip.
    let untouched = render("BT /F1 40 Tf 7 Tr ET 0 1 0 rg 0 0 64 64 re f");
    assert_eq!(center_rgb(&untouched), [0, 255, 0]);
}
