//! Link and widget actions: a link's `/JS` is read as data, and a push button's `/A` (else
//! `/AA /U`) and `/Next` chain decode without a script session.

use reader_core::action::NamedAction;
use reader_core::layers::LayerId;
use reader_core::{Document, LinkTarget};

/// A PDF from object bodies, numbered 1 on.
fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[test]
fn a_links_javascript_is_read_as_data() {
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [4 0 R 5 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [0 0 100 20] /A << /S /JavaScript /JS (this.getField(\"a\").value = 1;) /Next << /S /GoTo /D [3 0 R /Fit] >> >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [0 30 100 50] /A << /S /JavaScript /JS <FEFF0068006900200074006800650072006500> >> >>".to_vec(),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let links = doc.links(0);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, LinkTarget::JavaScript("this.getField(\"a\").value = 1;".into()));
    assert_eq!(links[0].next, vec![LinkTarget::Page { page: 0, top: None }], "the /Next chain follows the script");
    assert_eq!(links[1].target, LinkTarget::JavaScript("hi there".into()), "a UTF-16BE /JS string");
}

#[test]
fn a_push_buttons_actions_decode_without_scripts() {
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [7 0 R] /D << /ON [7 0 R] >> >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [4 0 R 5 0 R 6 0 R] >>".to_vec(),
        // /A wins: a layer switch.
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (layers) /Ff 65536 /Rect [0 0 100 20] /P 3 0 R /A << /S /SetOCGState /State [/OFF 7 0 R] >> >>".to_vec(),
        // No /A: the /AA /U is the action (a named page turn).
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (next) /Ff 65536 /Rect [0 30 100 50] /P 3 0 R /AA << /U << /S /Named /N /NextPage >> >> >>".to_vec(),
        // A script first, then a URI, then the destination of a GoTo.
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (chain) /Ff 65536 /Rect [0 60 100 80] /P 3 0 R /A << /S /JavaScript /JS (app.beep();) /Next [<< /S /URI /URI (https://example.com/) >> << /S /GoTo /D [3 0 R /Fit] >>] >> >>".to_vec(),
        b"<< /Type /OCG /Name (Layer A) >>".to_vec(),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let layers = doc.widget_actions(0, 4);
    assert_eq!(layers.len(), 1);
    let LinkTarget::SetOcgState(action) = &layers[0] else { panic!("{layers:?}") };
    assert_eq!(action.ops, vec![reader_core::layers::OcgStateOp::Off(vec![LayerId::new(7, 0)])]);

    let next = doc.widget_actions(0, 5);
    assert_eq!(next, vec![LinkTarget::Named(NamedAction::NextPage)], "the /AA /U is used when /A is absent");

    let chain = doc.widget_actions(0, 6);
    assert_eq!(
        chain,
        vec![
            LinkTarget::JavaScript("app.beep();".into()),
            LinkTarget::Uri("https://example.com/".into()),
            LinkTarget::Page { page: 0, top: None },
        ]
    );
    // A widget's OCG names an id the document's layer catalog resolves.
    let id = match &layers[0] {
        LinkTarget::SetOcgState(a) => match &a.ops[0] {
            reader_core::layers::OcgStateOp::Off(ids) => ids[0],
            _ => panic!(),
        },
        _ => panic!(),
    };
    assert!(doc.layers().unwrap().group(id).is_some());
}

/// A SubmitForm or Launch action on a link or a push button is data: its URL, fields, flags, or
/// its file, never silently dropped.
#[test]
fn submit_and_launch_actions_decode_on_links_and_buttons() {
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>".to_vec(),
        // A link that submits: a file-spec dictionary's /UF wins over /F, and a field reference
        // resolves to its /T.
        b"<< /Type /Annot /Subtype /Link /Rect [0 0 100 20] /A << /S /SubmitForm /F << /UF (https://forms.example.org/send) /F (ignored.html) >> /Fields [(name) 9 0 R] /Flags 256 >> >>".to_vec(),
        // Launch: /F, then /Win /F.
        b"<< /Type /Annot /Subtype /Link /Rect [0 30 100 50] /A << /S /Launch /F (report.exe) >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [0 60 100 80] /A << /S /Launch /Win << /F (cmd.exe) >> >> >>".to_vec(),
        // A push button that submits (its /A is data even with no script).
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (send) /Ff 65536 /Rect [0 90 100 110] /P 3 0 R /A << /S /SubmitForm /F (https://forms.example.org/button) /Fields [(name)] /Flags 4 >> >>".to_vec(),
        // A push button that launches an app.
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (launch) /Ff 65536 /Rect [0 120 100 140] /P 3 0 R /A << /S /Launch /F (helper.exe) >> >>".to_vec(),
        b"<< /T (email) >>".to_vec(),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let links = doc.links(0);
    assert_eq!(
        links[0].target,
        LinkTarget::SubmitForm {
            url: "https://forms.example.org/send".into(),
            fields: vec!["name".into(), "email".into()],
            flags: 256,
        }
    );
    assert_eq!(links[1].target, LinkTarget::Launch { target: "report.exe".into() });
    assert_eq!(links[2].target, LinkTarget::Launch { target: "cmd.exe".into() }, "/Win /F");

    assert_eq!(
        doc.widget_actions(0, 7),
        vec![LinkTarget::SubmitForm {
            url: "https://forms.example.org/button".into(),
            fields: vec!["name".into()],
            flags: 4,
        }]
    );
    assert_eq!(doc.widget_actions(0, 8), vec![LinkTarget::Launch { target: "helper.exe".into() }]);
}
#[test]
fn direct_dict_annots_reversed_rect_hex_js_and_null_entries() {
    // EasyEDA-style direct-dictionary /Link with reversed /Rect [x0 y1 x1 y0] (y1 < y0) and a
    // UTF-16BE hex /JS string padded with spaces, preceded by null and a dangling ref in /Annots.
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        concat!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 848.88 601.59] /Annots [",
            " null 999 0 R ",
            "<</Type /Annot /Subtype /Link /Rect [324.72 460.80 336.96 445.68] /Border [0 0 0] ",
            "/A << /Type /Action /S /JavaScript /JS < FEFF0061006c006500720074002800310029 > >> >> ",
            "<</Type /Annot /Subtype /Widget /FT /Btn /T (inline_btn) /Ff 65536 /Rect [10 10 40 30] /A << /S /Named /N /NextPage >> >> ",
            "<</Type /Annot /Subtype /Text /Rect [50 50 70 70] /Contents (inline note) >> ",
            "4 0 R",
            " ] >>"
        ).as_bytes().to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [10 200 110 220] /A << /S /URI /URI (https://example.org/indirect) >> >>".to_vec(),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let links = doc.links(0);
    assert_eq!(links.len(), 2, "both direct and indirect links after null/dangling entries must be read: {links:?}");
    assert_eq!(links[0].target, LinkTarget::JavaScript("alert(1)".into()));
    // Reversed user-space rect [324.72, 460.80, 336.96, 445.68] on 601.59pt page -> normalized page-space rect.
    assert!(links[0].rect[0] < links[0].rect[2] && links[0].rect[1] < links[0].rect[3], "rect must be normalized: {:?}", links[0].rect);
    assert!((links[0].rect[0] - 324.72).abs() < 0.05 && (links[0].rect[2] - 336.96).abs() < 0.05);
    assert!((links[0].rect[1] - (601.59 - 460.80)).abs() < 0.05 && (links[0].rect[3] - (601.59 - 445.68)).abs() < 0.05);
    assert_eq!(links[1].target, LinkTarget::Uri("https://example.org/indirect".into()));
    assert!(doc.has_markup(0), "direct markup after null/dangling entries must be detected");
    assert_eq!(doc.form_fields(0), 1, "direct widget after null/dangling entries must be counted");
    assert!(doc.widget_actions(0, 3).is_empty(), "direct widget must not match enclosing page object number");
}
