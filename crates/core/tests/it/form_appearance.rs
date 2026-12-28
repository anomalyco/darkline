//! Form widgets opened before an editor has written appearances (#502–504).

use super::cjk_and_jpx::{obj, pdf, stream};
use reader_core::{CancelToken, Document, RenderRequest};

fn form(fields: &[&str]) -> Document {
    form_with(fields, b"")
}

/// The fields after objects 1-4, then a 70 x 30 form XObject drawing `appearance`.
fn form_with(fields: &[&str], appearance: &[u8]) -> Document {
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
    objs.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 70 30]", appearance));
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

#[test]
fn check_box_off_without_an_off_appearance_draws_empty() {
    // The blank W-9's boxes: `/AS /Off`, and `/AP /N` has only the on state. An off box shows no
    // tick, whatever its one appearance draws; an on box (`/AS`, else the field's `/V`) shows it.
    let cases = [
        ("/AS /Off", false),
        ("/AS /Off /V /1", false),
        ("/V /Off", false),
        ("", false),
        ("/Parent << /FT /Btn /V /Off >>", false),
        ("/AS /1", true),
        ("/V /1", true),
        ("/Parent << /FT /Btn /V /1 >>", true),
    ];
    for (state, ticked) in cases {
        let btn = if state.contains("/Parent") { "" } else { "/FT /Btn" };
        let doc = form_with(&[&format!("{btn} /Rect [10 50 80 80] {state} /AP << /N << /1 6 0 R >> >>")], b"0 g 0 0 70 30 re f");
        let image = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        assert_eq!(image.data.iter().any(|&c| c < 128), ticked, "{state}");
    }
    // Not a button: the one appearance it has is still drawn.
    let doc = form_with(&["/FT /Tx /Rect [10 50 80 80] /AS /Off /AP << /N << /1 6 0 R >> >>"], b"0 g 0 0 70 30 re f");
    assert!(doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap().data.iter().any(|&c| c < 128));
}

#[test]
fn synthesized_appearances_escape_dangerous_font_names_in_da() {
    // A registered font name with NUL and slash bytes, encoded in the resource dictionary as
    // `#00`/`#2F`. Put raw into a `/DA`, its bytes would end the name and run `/Im0 Do` (after
    // `ET Q q ... cm`) and break the text; escaped as `#XX` they stay one name.
    let malicious = [b"F".as_slice(), b"\0ET\0Q\0q\0", b"200\0", b"0\0", b"0\0", b"200\0", b"10\0", b"60\0", b"cm\0/Im0\0Do"].concat();
    let key: String = malicious
        .iter()
        .map(|&b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("#{b:02X}") })
        .collect();
    let mut da = b"/".to_vec();
    for &b in &malicious {
        match b {
            0 => da.extend_from_slice(b"\\000"),
            b'(' | b')' | b'\\' => {
                da.push(b'\\');
                da.push(b);
            }
            0x21..=0x7E => da.push(b),
            _ => da.extend_from_slice(format!("\\{b:03o}").as_bytes()),
        }
    }
    da.extend_from_slice(b" 12 Tf 0 g");
    let acro = format!(
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R] /DR << /Font << /{key} 4 0 R >> /XObject << /Im0 7 0 R >> >> >> >>"
    );
    let mut free = b"<< /Type /Annot /Subtype /FreeText /Rect [10 60 190 95] /Contents (LabelFree) /DA (".to_vec();
    free.extend_from_slice(&da);
    free.extend_from_slice(b") >>");
    let mut widget = b"<< /Type /Annot /Subtype /Widget /FT /Tx /Rect [10 15 190 50] /V (LabelWidget) /DA (".to_vec();
    widget.extend_from_slice(&da);
    widget.extend_from_slice(b") >>");
    let objs = vec![
        obj(&acro),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 120] /Annots [5 0 R 6 0 R] >>"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"),
        free,
        widget,
        stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[255, 0, 0]),
    ];
    let doc = Document::from_bytes(pdf(&objs), None).unwrap();
    let text = doc.text_page(0).unwrap().text();
    assert!(text.contains("LabelFree"), "{text:?}");
    assert!(text.contains("LabelWidget"), "{text:?}");
    let image = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let red = image.data.as_chunks::<4>().0.iter().any(|p| p[0] > 200 && p[1] < 50 && p[2] < 50);
    assert!(!red, "injected /Im0 Do drew the red image");
}
