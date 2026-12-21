//! Form widgets opened before an editor has written appearances (#502–504).

use super::cjk_and_jpx::{obj, pdf, stream};
use reader_core::{CancelToken, Document, RenderRequest};

fn form(fields: &[&str]) -> Document {
    let refs = (5..5 + fields.len()).map(|n| format!("{n} 0 R ")).collect::<String>();
    let mut objs = vec![
        obj(&format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{refs}] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 4 0 R >> >> >> >>")),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 120] /Annots [{refs}] >>")),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"),
    ];
    for field in fields {
        objs.push(obj(&format!("<< /Type /Annot /Subtype /Widget {field} >>")));
    }
    objs.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 70 30]", b""));
    Document::from_bytes(pdf(&objs), None).unwrap()
}

#[test]
fn push_button_caption_only_without_an_appearance() {
    let doc = form(&[
        "/FT /Btn /Ff 65536 /Rect [10 50 80 80] /MK << /CA (Reset all but a) >>",
        "/FT /Btn /Ff 65536 /Rect [90 50 160 80] /MK << /CA (Hidden) >> /AP << /N 7 0 R >>",
    ]);
    assert_eq!(doc.text_page(0).unwrap().text().trim(), "Reset all but a");
    let mut req = RenderRequest::page(0, 1.0);
    let ink = |req: &RenderRequest| doc.render(req, &CancelToken::new()).unwrap().data.iter().any(|&c| c < 128);
    assert!(ink(&req));
    req.annotations = false;
    assert!(!ink(&req));
}

#[test]
fn choice_labels_and_selected_list_row() {
    let doc = form(&[
        "/FT /Ch /Ff 131072 /Rect [10 95 190 115] /Opt [[(r) (Red)] [(g) (Green)]] /V (g)",
        "/FT /Ch /Ff 393216 /Rect [10 70 190 90] /Opt [(Red)] /V (Custom)",
        "/FT /Ch /Ff 2097152 /Rect [10 17 190 65] /TI 1 /Opt [(Sun) (Mon) (Tue) (Wed) (Thu)] /V [(Tue)] /I [2]",
    ]);
    let text = doc.text_page(0).unwrap().text();
    assert_eq!(text.split_whitespace().collect::<Vec<_>>(), ["Green", "Custom", "Mon", "Tue", "Wed"]);
    let image = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    // Sample each row clear of the label.
    let highlighted = |y: usize| {
        let at = (y * 200 + 150) * 4;
        image.data[at] < image.data[at + 2]
    };
    assert_eq!([highlighted(64), highlighted(79), highlighted(94)], [false, true, false]);
}

#[test]
fn win_ansi_amount_from_pdf_doc_encoding_and_utf16() {
    for value in ["<A0313030>", "<FEFF20AC003100300030>"] {
        let doc = form(&[&format!("/FT /Tx /Rect [10 50 190 80] /V {value}")]);
        assert_eq!(doc.text_page(0).unwrap().text().trim(), "€100");
    }
}
