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

#[test]
fn issue_1146_fitr_reversed_rotated_cropped_and_partial_destinations() {
    // Pages:
    //   obj 3 (page 0): 500x640, Rotate 0   (holds all test links)
    //   obj 4 (page 1): 500x640, Rotate 0   (unrotated target)
    //   obj 5 (page 2): 500x640, Rotate 90  (displayed 640x500)
    //   obj 6 (page 3): 500x640, Rotate 180 (displayed 500x640)
    //   obj 7 (page 4): 500x640, Rotate 270 (displayed 640x500)
    //   obj 8 (page 5): MediaBox/CropBox [-100 -200 400 440], Rotate 0 (500x640 shifted)
    let link = |idx: usize, action_or_dest: &str| {
        let y0 = 600 - idx * 30;
        let y1 = y0 + 20;
        format!("<< /Type /Annot /Subtype /Link /Rect [20 {y0} 200 {y1}] {action_or_dest} >>").into_bytes()
    };
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R /Outlines 25 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] /Count 6 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Annots [9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 16 0 R 17 0 R 18 0 R 19 0 R 20 0 R 21 0 R 22 0 R 23 0 R 24 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 90 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 180 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 270 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [-100 -200 400 440] /CropBox [-100 -200 400 440] >>".to_vec(),
    ];
    // 9: reversed vertical /FitR (issue #1146 Link A)
    objs.push(link(0, "/A << /S /GoTo /D [4 0 R /FitR 0 640 500 0] >>"));
    // 10: control /FitR (issue #1146 Link B)
    objs.push(link(1, "/A << /S /GoTo /D [4 0 R /FitR 0 0 500 640] >>"));
    // 11: reversed horizontal /FitR
    objs.push(link(2, "/Dest [4 0 R /FitR 500 0 0 640]"));
    // 12: reversed both axes sub-rect
    objs.push(link(3, "/Dest [4 0 R /FitR 300 420 100 300]"));
    // 13: partial /FitR with null left and reversed vertical (no promoted right->left)
    objs.push(link(4, "/Dest [4 0 R /FitR null 640 500 0]"));
    // 14: partial /FitR with null vertical coords on 0-deg page
    objs.push(link(5, "/Dest [4 0 R /FitR 100 null 300 null]"));
    // 15: single-sided vertical /FitR (top is null -> must not promote bottom=0 to top=640)
    objs.push(link(6, "/Dest [4 0 R /FitR 0 0 500 null]"));
    // 16..17: Rotate 90 normal and reversed
    objs.push(link(7, "/Dest [5 0 R /FitR 100 200 300 500]"));
    objs.push(link(8, "/Dest [5 0 R /FitR 300 500 100 200]"));
    // 18..19: Rotate 180 normal and reversed
    objs.push(link(9, "/Dest [6 0 R /FitR 100 200 300 500]"));
    objs.push(link(10, "/Dest [6 0 R /FitR 300 500 100 200]"));
    // 20..21: Rotate 270 normal and reversed
    objs.push(link(11, "/Dest [7 0 R /FitR 100 200 300 500]"));
    objs.push(link(12, "/Dest [7 0 R /FitR 300 500 100 200]"));
    // 22: negative CropBox reversed /FitR
    objs.push(link(13, "/Dest [8 0 R /FitR -100 440 400 -200]"));
    // 23: remote /GoToR reversed /FitR
    objs.push(link(14, "/A << /S /GoToR /F (other.pdf) /D [0 /FitR 0 640 500 0] >>"));
    // 24: /XYZ with null left (verifies next_num advances past null)
    objs.push(link(15, "/Dest [4 0 R /XYZ null 440 0]"));
    // 25..26: outline with reversed /FitR
    objs.push(b"<< /Type /Outlines /First 26 0 R /Last 26 0 R >>".to_vec());
    objs.push(b"<< /Title (Page Two) /Parent 25 0 R /Dest [4 0 R /FitR 0 640 500 0] >>".to_vec());

    let doc = Document::from_bytes(pdf(&objs), None).unwrap();
    let links = doc.links(0);
    assert_eq!(links.len(), 16);

    let expect_page_link = |idx: usize, page: usize, top: Option<f32>, left: Option<f32>, area: Option<[f32; 4]>| {
        let l = &links[idx];
        assert_eq!(l.target, LinkTarget::Page { page, top }, "link {idx} target");
        assert_eq!(l.place.left, left, "link {idx} place.left");
        assert_eq!(l.place.area, area, "link {idx} place.area");
        if let (Some(t), Some(a)) = (top, area) {
            let frame = doc.dest_frame(page, Some(t), l.place).unwrap();
            assert!((frame.y - t).abs() < 0.01, "link {idx} preview y {} != click top {t}", frame.y);
            assert!((frame.y - a[1].max(0.0)).abs() < 0.01, "link {idx} preview y {} != area[1] {}", frame.y, a[1]);
        }
    };

    expect_page_link(0, 1, Some(0.0), Some(0.0), Some([0.0, 0.0, 500.0, 640.0]));
    expect_page_link(1, 1, Some(0.0), Some(0.0), Some([0.0, 0.0, 500.0, 640.0]));
    expect_page_link(2, 1, Some(0.0), Some(0.0), Some([0.0, 0.0, 500.0, 640.0]));
    expect_page_link(3, 1, Some(220.0), Some(100.0), Some([100.0, 220.0, 300.0, 340.0]));
    expect_page_link(4, 1, Some(0.0), None, None);
    expect_page_link(5, 1, None, Some(100.0), None);
    expect_page_link(6, 1, None, Some(0.0), None);
    expect_page_link(7, 2, Some(100.0), Some(200.0), Some([200.0, 100.0, 500.0, 300.0]));
    expect_page_link(8, 2, Some(100.0), Some(200.0), Some([200.0, 100.0, 500.0, 300.0]));
    expect_page_link(9, 3, Some(200.0), Some(200.0), Some([200.0, 200.0, 400.0, 500.0]));
    expect_page_link(10, 3, Some(200.0), Some(200.0), Some([200.0, 200.0, 400.0, 500.0]));
    expect_page_link(11, 4, Some(200.0), Some(140.0), Some([140.0, 200.0, 440.0, 400.0]));
    expect_page_link(12, 4, Some(200.0), Some(140.0), Some([140.0, 200.0, 440.0, 400.0]));
    expect_page_link(13, 5, Some(0.0), Some(0.0), Some([0.0, 0.0, 500.0, 640.0]));

    match &links[14].target {
        LinkTarget::GoToR { dest, .. } => {
            assert_eq!(*dest, Some(reader_core::gotor::RemoteDest::Explicit { page: 0, top: Some(640.0) }));
        }
        other => panic!("expected GoToR, got {other:?}"),
    }
    expect_page_link(15, 1, Some(200.0), None, None);

    let outline = doc.outline();
    assert_eq!(outline.len(), 1);
    assert_eq!(outline[0].page, Some(1));
    assert_eq!(outline[0].top, Some(0.0));
}
