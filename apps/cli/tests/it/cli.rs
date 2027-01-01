//! The critical paths end to end through the CLI, against a fixture built in code (and the corpus,
//! when `corpus/` is there).

use crate::common::*;
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn text_of(file: &str) -> String {
    ok(&["text", file])
}

fn qpdf_check(file: &str) {
    qpdf_check_pw(file, None);
}

/// `qpdf --check`, with the password of an encrypted file.
fn qpdf_check_pw(file: &str, password: Option<&str>) {
    let qpdf = ["qpdf", "/opt/homebrew/bin/qpdf"].into_iter().map(String::from).chain(std::env::var("HOME").ok().map(|h| format!("{h}/.local/bin/qpdf"))).find(|q| std::process::Command::new(q).arg("--version").output().is_ok());
    if let Some(q) = qpdf {
        let mut args = vec!["--check".to_string(), file.to_string()];
        if let Some(pw) = password {
            args.insert(0, format!("--password={pw}"));
        }
        let o = std::process::Command::new(q).args(&args).output().unwrap();
        assert!(o.status.success(), "qpdf --check {file}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
}

#[test]
fn inspect_facts() {
    let d = tmp("facts");
    let f = fixture(&d);
    let f = s(&f);
    let info = json(&["info", f]);
    assert_eq!(info["schema"], "reader.info/1");
    assert_eq!(info["page_count"], 3);
    assert_eq!(info["title"], "Fixture");
    assert_eq!((&info["structure"]["page_layout"], &info["structure"]["direction"]), (&serde_json::json!("TwoPageRight"), &serde_json::json!("R2L")));
    assert_eq!(info["structure"]["form_fields"], 1);
    assert_eq!(info["structure"]["attachments"], 1);
    assert_eq!(info["structure"]["links"], 2);
    assert_eq!(info["pages"][2]["rotation"], 90);
    assert_eq!(info["pages"][2]["width"], 792.0);
    let links = json(&["links", f]);
    let by_kind = |k: &str| links["links"].as_array().unwrap().iter().find(|l| l["kind"] == k).unwrap().clone();
    assert_eq!(by_kind("uri")["uri"], "https://example.com/");
    assert_eq!(by_kind("uri")["text"], "Hello World");
    assert_eq!(by_kind("goto")["dest"]["page"], 2);
    assert_eq!(by_kind("goto")["text"], "Go to page two");
    let ann = json(&["annotations", f, "--type", "highlight"]);
    assert_eq!(ann["annotations"][0]["contents"], "check this");
    assert_eq!(ann["annotations"][0]["author"], "Reviewer");
    assert!(ann["annotations"][0]["text"].as_str().unwrap().starts_with("Second line"));
    let forms = json(&["forms", f]);
    assert_eq!(forms["fields"][0]["name"], "name");
    assert_eq!(forms["fields"][0]["value"], "Ada");
    assert_eq!(forms["fields"][0]["widgets"][0]["page"], 2);
    // Extract the attachment.
    let out = d.join("att");
    let a = json(&["attachments", f, "--extract", s(&out)]);
    assert_eq!(a["extracted"][0]["bytes"], 3);
    assert_eq!(std::fs::read(out.join("hello.txt")).unwrap(), b"hi\n");
    assert_eq!(ok(&["attachments", f, "--index", "1", "--stdout"]), "hi\n");
}

#[test]
fn text_formats_and_search() {
    let d = tmp("text");
    let f = fixture(&d);
    let f = s(&f);
    let t = text_of(f);
    assert!(t.contains("Hello World") && t.contains("Page two") && t.contains('\x0c'));
    let md = ok(&["text", f, "--format", "markdown"]);
    assert!(md.contains("<!-- page 1 -->") && md.contains("# Hello World"), "{md}");
    let hocr = ok(&["text", f, "--format", "hocr", "-p", "1"]);
    assert!(hocr.contains("class=\"ocrx_word\"") && hocr.contains(">Hello</span>"));
    let lay = ok(&["text", f, "--layout", "-p", "1"]);
    assert!(lay.contains("Hello World"));
    let chars = json_lines(&["chars", f, "-p", "1"]);
    assert_eq!(chars[0]["chars"][0]["c"], "H");
    let hits = json(&["search", f, r"\d{3}-\d{2}-\d{4}", "--regex"]);
    assert_eq!(hits["hit_count"], 1);
    assert_eq!(hits["hits"][0]["text"], "123-45-6789");
    // grep: file:page:line, exit 1 on no match.
    let g = ok(&["grep", "-i", "page t", f]);
    assert!(g.lines().any(|l| l.ends_with(":2:1:Page two")), "{g}");
    assert_eq!(run(&["grep", "nothing-like-this", f]).status.code(), Some(1));
    // Determinism: same input, same bytes.
    assert_eq!(ok(&["text", f, "--json", "--detail", "words"]), ok(&["text", f, "--json", "--detail", "words"]));
    // Stdin.
    let o = run_stdin(&["info", "-", "--json", "--no-analysis"], &std::fs::read(f).unwrap());
    assert!(o.status.success());
}

#[test]
fn hocr_ids_unique_across_inputs_and_preserved_for_single_file() {
    use std::collections::HashSet;

    let d = tmp("hocr-ids");
    let first = fixture(&d);
    let second = d.join("second.pdf");
    std::fs::copy(&first, &second).unwrap();
    let f1 = s(&first);
    let f2 = s(&second);

    let id_re = regex::Regex::new(r#"id="([^"]+)""#).unwrap();
    let page_re = regex::Regex::new(r#"<div class="ocr_page" id="([^"]+)" title="image &quot;([^&]+)&quot;; bbox [^;]+; ppageno (\d+)">"#).unwrap();
    let assert_unique_ids = |label: &str, html: &str| -> Vec<String> {
        assert!(html.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"), "{label}: missing XML header");
        assert!(html.ends_with("</body>\n</html>\n"), "{label}: missing XHTML trailer");
        let ids: Vec<String> = id_re.captures_iter(html).map(|c| c[1].to_string()).collect();
        assert!(!ids.is_empty(), "{label}: expected hOCR IDs");
        let mut seen = HashSet::new();
        for id in &ids {
            assert!(seen.insert(id.as_str()), "{label}: duplicate hOCR id {id:?} in:\n{html}");
        }
        ids
    };

    // Multi-file export: distinct document-order IDs while keeping source filenames and local ppageno.
    let two = ok(&["text", f1, f2, "--format", "hocr", "-p", "1"]);
    let two_ids = assert_unique_ids("two-files-p1", &two);
    let two_pages: Vec<(String, String, String)> = page_re.captures_iter(&two).map(|c| (c[1].into(), c[2].into(), c[3].into())).collect();
    assert_eq!(two_pages, vec![("page_1".into(), f1.into(), "0".into()), ("page_2".into(), f2.into(), "0".into())]);
    assert!(two_ids.iter().any(|id| id == "line_1_1") && two_ids.iter().any(|id| id == "word_1_1_1"));
    assert!(two_ids.iter().any(|id| id == "line_2_1") && two_ids.iter().any(|id| id == "word_2_1_1"));

    // Multi-file reversed multi-page export: sequential page IDs, per-file ppageno preserved.
    let rev = ok(&["text", f1, f2, "--format", "hocr", "-p", "2,1"]);
    assert_unique_ids("two-files-reversed", &rev);
    let rev_pages: Vec<(String, String, String)> = page_re.captures_iter(&rev).map(|c| (c[1].into(), c[2].into(), c[3].into())).collect();
    assert_eq!(
        rev_pages,
        vec![
            ("page_1".into(), f1.into(), "1".into()),
            ("page_2".into(), f1.into(), "0".into()),
            ("page_3".into(), f2.into(), "1".into()),
            ("page_4".into(), f2.into(), "0".into()),
        ]
    );

    // Repeated input path still produces distinct IDs.
    let dup_path = ok(&["text", f1, f1, "--format", "hocr", "-p", "1"]);
    assert_unique_ids("repeated-path", &dup_path);
    let dup_pages: Vec<(String, String, String)> = page_re.captures_iter(&dup_path).map(|c| (c[1].into(), c[2].into(), c[3].into())).collect();
    assert_eq!(dup_pages, vec![("page_1".into(), f1.into(), "0".into()), ("page_2".into(), f1.into(), "0".into())]);

    // Single-file `-p 2`: keeps source page number in IDs (`page_2`) and 0-based `ppageno 1`.
    let single_p2 = ok(&["text", f1, "--format", "hocr", "-p", "2"]);
    let single_p2_ids = assert_unique_ids("single-p2", &single_p2);
    let p2_pages: Vec<(String, String, String)> = page_re.captures_iter(&single_p2).map(|c| (c[1].into(), c[2].into(), c[3].into())).collect();
    assert_eq!(p2_pages, vec![("page_2".into(), f1.into(), "1".into())]);
    assert!(single_p2_ids.iter().any(|id| id == "line_2_1") && single_p2_ids.iter().any(|id| id == "word_2_1_1"));
    assert!(!single_p2_ids.iter().any(|id| id == "page_1"));

    // Single-file repeated page selection (`-p 1,1`): deduplicated, zero duplicate IDs.
    let single_rep = ok(&["text", f1, "--format", "hocr", "-p", "1,1"]);
    assert_unique_ids("single-p1-repeated", &single_rep);
    let rep_pages: Vec<(String, String, String)> = page_re.captures_iter(&single_rep).map(|c| (c[1].into(), c[2].into(), c[3].into())).collect();
    assert_eq!(rep_pages, vec![("page_1".into(), f1.into(), "0".into())]);
}

#[test]
fn search_one_shot_honors_max_hits_and_context_and_huge_context() {
    let d = tmp("search-limits");
    let f = fixture(&d);
    let f = s(&f);
    // Three "page t" hits across the fixture's three pages; stop after two.
    let hits = json(&["search", f, "page t", "--max-hits", "2", "--context", "2"]);
    assert_eq!(hits["hit_count"], 2);
    assert_eq!(hits["hits"][0]["page"], 1);
    assert_eq!(hits["hits"][0]["text"], "page t");
    assert_eq!(hits["hits"][0]["before"], "o ");
    assert_eq!(hits["hits"][0]["after"], "wo");
    assert_eq!(hits["hits"][1]["page"], 2);
    assert_eq!(hits["hits"][1]["text"], "Page t");
    assert_eq!(hits["hits"][1]["before"], "");
    assert_eq!(hits["hits"][1]["after"], "wo");

    // --max-hits 1 keeps only the first page's first hit.
    let single = json(&["search", f, "page t", "--max-hits", "1"]);
    assert_eq!(single["hit_count"], 1);
    assert_eq!(single["hits"][0]["page"], 1);

    // A context larger than the page end clamps at the page's end without overflowing.
    let big = usize::MAX.to_string();
    let huge = json(&["search", f, "page t", "--context", big.as_str(), "--max-hits", "1"]);
    assert_eq!(huge["hit_count"], 1);
    assert_eq!(huge["hits"][0]["page"], 1);
    assert_eq!(huge["hits"][0]["text"], "page t");
    assert_eq!(huge["hits"][0]["before"], "Hello World Second line 123-45-6789 here Go to ");
    assert_eq!(huge["hits"][0]["after"], "wo");
}

/// A case-sensitive query with a capital finds nothing on a page without one (it found every
/// lower-case match there: the case check read only the page's capitals).
#[test]
fn case_sensitive_search_on_a_page_without_capitals() {
    use lopdf::{Document, Object, Stream, dictionary};
    let d = tmp("case");
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
    let contents = doc.add_object(Stream::new(dictionary! {}, b"BT /F1 12 Tf 72 700 Td (the cat sat) Tj ET".to_vec()));
    let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => contents, "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } } });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let f = d.join("lower.pdf");
    doc.save(&f).unwrap();
    let hits = |q: &str| json(&["search", s(&f), q, "--case-sensitive"])["hit_count"].clone();
    assert_eq!(hits("Cat"), 0);
    assert_eq!(hits("cat"), 1);
}

#[test]
fn render_formats() {
    let d = tmp("render");
    let f = fixture(&d);
    let f = s(&f);
    let r = json(&["render", f, "-p", "1", "--scale", "1", "-o", s(&d.join("p{page}.png"))]);
    assert_eq!(r["outputs"][0]["width"], 612);
    assert_eq!(r["outputs"][0]["height"], 792);
    let png = std::fs::read(d.join("p1.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    ok(&["render", f, "-p", "3", "--thumbnail", "100", "-o", s(&d.join("t.jpg"))]);
    assert!(std::fs::read(d.join("t.jpg")).unwrap().starts_with(&[0xFF, 0xD8]));
    let sheet = json(&["render", f, "--sheet", s(&d.join("sheet.png")), "--columns", "3", "--thumbnail", "64"]);
    assert_eq!(sheet["sheet"]["tiles"].as_array().unwrap().len(), 3);
    let o = run(&["render", f, "-p", "1", "--background", "transparent", "--scale", "0.5", "-o", "-"]);
    assert!(o.stdout.starts_with(b"\x89PNG"));
    // A fractional-origin region at 90 dpi (1.25x) must cover ceil((x + w) * scale) and
    // ceil((y + h) * scale) rather than floor(x * scale) + ceil(w * scale), which clips 1 px.
    let reg = json(&["render", f, "-p", "1", "--dpi", "90", "--region", "204.5,100.5,204.5,100.5", "-o", s(&d.join("reg.png"))]);
    assert_eq!(reg["outputs"][0]["width"], 257);
    assert_eq!(reg["outputs"][0]["height"], 127);
}

#[test]
fn render_sheet_streaming_and_limits() {
    let d = tmp("render-sheet");
    let f = fixture(&d);
    let f = s(&f);
    let decode = |p: &Path| -> (u32, u32, Vec<u8>) {
        let bytes = std::fs::read(p).unwrap();
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    };
    let cases: Vec<(Vec<&str>, usize)> = vec![
        (vec!["-p", "1", "--columns", "3", "--thumbnail", "48"], 1),
        (vec!["--columns", "2", "--thumbnail", "48"], 3),
        (vec!["--columns", "1", "--thumbnail", "48"], 3),
        (vec!["--columns", "3", "--thumbnail", "48"], 3),
    ];
    for (ci, (args, pages)) in cases.into_iter().enumerate() {
        let mut decoded = Vec::new();
        for threads in ["1", "4"] {
            let path = d.join(format!("stream-{ci}-t{threads}.png"));
            let mut cmd = vec!["render", f, "--sheet", s(&path), "--threads", threads];
            cmd.extend(args.iter().copied());
            let rep = json(&cmd);
            assert_eq!(rep["sheet"]["tiles"].as_array().unwrap().len(), pages, "{args:?}");
            let (w, h, rgba) = decode(&path);
            assert_eq!(u64::from(w), rep["sheet"]["width"].as_u64().unwrap(), "{args:?}");
            assert_eq!(u64::from(h), rep["sheet"]["height"].as_u64().unwrap(), "{args:?}");
            decoded.push((w, h, rgba));
        }
        assert_eq!(decoded[0], decoded[1], "{args:?} differs between --threads 1 and 4");
    }
    let bad_cases: Vec<(&str, Vec<&str>)> = vec![
        ("too-large-u32", vec!["--thumbnail", "4294967295", "--columns", "4"]),
        ("too-large-i32", vec!["--thumbnail", "2147483647", "--columns", "2"]),
        ("too-many-columns", vec!["--thumbnail", "1000000000", "--columns", "3"]),
        ("huge-buffer", vec!["-p", "1", "--thumbnail", "1000000000", "--columns", "1"]),
        ("zero-thumbnail", vec!["--thumbnail", "0"]),
    ];
    for (name, extra) in bad_cases {
        let sheet = d.join(format!("bad-{name}.png"));
        let mut cmd = vec!["render", f, "--sheet", s(&sheet), "--json"];
        cmd.extend(extra);
        let o = run(&cmd);
        assert_eq!(o.status.code(), Some(2), "{name}: {}", String::from_utf8_lossy(&o.stderr));
        let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
        assert_eq!(err["error"]["code"], "invalid_argument", "{name}");
        assert!(!sheet.exists(), "{name} wrote the sheet");
    }
    for entry in std::fs::read_dir(&d).unwrap() {
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        assert!(!name.contains(".tmp"), "leftover temporary file {name}");
    }
}

#[test]
fn security_and_metadata() {
    let d = tmp("sec");
    let f = fixture(&d);
    let f = s(&f);
    let enc = d.join("enc.pdf");
    ok(&["encrypt", f, "--user-password-file", &password_file(&d, "pw"), "--owner-password-file", &password_file(&d, "own"), "--allow", "print", "-o", s(&enc)]);
    let o = run(&["info", s(&enc), "--json"]);
    assert_eq!(o.status.code(), Some(5));
    let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert_eq!(err["error"]["code"], "encrypted");
    assert!(err["error"]["hint"].is_string());
    let info = json(&["info", s(&enc), "--password-file", &password_file(&d, "pw")]);
    assert_eq!(info["structure"]["security"]["method"], "AES-256");
    assert_eq!(info["structure"]["security"]["permissions"]["copy"], false);
    assert_eq!(info["structure"]["security"]["permissions"]["print"], true);
    assert!(ok(&["text", s(&enc), "--password-file", &password_file(&d, "pw")]).contains("Hello World"));
    let dec = d.join("dec.pdf");
    ok(&["decrypt", s(&enc), "--password-file", &password_file(&d, "pw"), "-o", s(&dec)]);
    assert!(text_of(s(&dec)).contains("Hello World"));
    qpdf_check(s(&dec));
    let meta = d.join("meta.pdf");
    ok(&["metadata", "set", f, "--title", "Neu Ü", "--set", "Company=ACME", "--unset", "author", "-o", s(&meta)]);
    let m = json(&["metadata", "get", s(&meta)]);
    assert_eq!(m["title"], "Neu Ü");
    assert_eq!(m["custom"]["Company"], "ACME");
    assert!(m["author"].is_null());
}

/// An encrypted document stays encrypted when redacted (the security review's H-4): the output
/// needs the same password, and its text is gone.
#[test]
fn redact_keeps_encryption() {
    let d = tmp("redact-enc");
    let f = fixture(&d);
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&f), "--user-password-file", &password_file(&d, "pw"), "--owner-password-file", &password_file(&d, "own"), "-o", s(&enc)]);
    let out = d.join("red.pdf");
    ok(&["redact", s(&enc), "--password-file", &password_file(&d, "pw"), "--text", "Hello World", "-o", s(&out)]);
    let open = run(&["text", s(&out)]);
    assert!(!open.status.success(), "the redacted output opens without the password: {}", String::from_utf8_lossy(&open.stdout));
    let t = ok(&["text", s(&out), "--password-file", &password_file(&d, "pw")]);
    assert!(!t.contains("Hello World") && t.contains("Second line"), "{t}");
    qpdf_check_pw(s(&out), Some("pw"));
}

/// A page holding "SECRET" in every place a PDF keeps text or a picture of it: the page's text,
/// its thumbnail, an image's soft mask, a drawing, a form field and the XFA, marked content (its
/// properties inline and named) and the structure tree, a soft mask's group, a tiling pattern's
/// cell, a bookmark, the document's properties and XMP.
fn leak_fixture(path: &Path) {
    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    }
    let content = b"/P << /MCID 0 /ActualText (SECRET) >> BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj ET EMC BT /F1 20 Tf 20 50 Td (public) Tj ET 0 g 120 140 30 30 re f q 40 0 0 40 150 20 cm /Im1 Do Q q /GS1 gs 0 g 0 140 110 40 re f Q q /Pattern cs /P1 scn 0 140 110 40 re f Q /Span /MC1 BDC EMC";
    let alpha: Vec<u8> = (0..64).map(|i| if i % 8 == i / 8 { 255 } else { 0 }).collect();
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] /XFA 7 0 R >> /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> /Outlines 10 0 R /Metadata 12 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 14 0 R >> /ExtGState << /GS1 17 0 R >> /Pattern << /P1 19 0 R >> /Properties << /MC1 << /ActualText (SECRET) >> >> >> /Annots [6 0 R] /Thumb 13 0 R /StructParents 0 >>".to_vec(),
        stream("", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /FT /Tx /T (name) /V (SECRET NAME) /Type /Annot /Subtype /Widget /Rect [18 140 105 172] /P 3 0 R >>".to_vec(),
        stream("", b"<xdp:xdp><xfa:datasets><data><name>SECRET NAME</name></data></xfa:datasets></xdp:xdp>"),
        b"<< /Type /StructTreeRoot /K [9 0 R] >>".to_vec(),
        b"<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 0 /ActualText (SECRET) /Alt (a SECRET picture) >>".to_vec(),
        b"<< /Type /Outlines /First 11 0 R /Last 11 0 R /Count 1 >>".to_vec(),
        b"<< /Title (The SECRET chapter) /Parent 10 0 R /Dest [3 0 R /Fit] >>".to_vec(),
        stream("/Type /Metadata /Subtype /XML", b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><dc:title>SECRET report</dc:title></x:xmpmeta>"),
        stream("/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", &[0, 255, 255, 0]),
        stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 15 0 R", &[255u8; 192]),
        stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8", &alpha),
        b"<< /Title (SECRET report) /Author (Someone) >>".to_vec(),
        b"<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 18 0 R >> >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Font << /F1 5 0 R >> >>", b"1 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        stream("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 200 200] /XStep 200 /YStep 200 /Resources << /Font << /F1 5 0 R >> >>", b"0 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
    ];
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
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 16 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    std::fs::write(path, out).unwrap();
}

/// The file with every stream decompressed (qpdf --qdf), when qpdf is there.
fn qpdf_plain(file: &Path, password: Option<&str>) -> Option<Vec<u8>> {
    let q = ["qpdf", "/opt/homebrew/bin/qpdf"].into_iter().map(String::from).chain(std::env::var("HOME").ok().map(|h| format!("{h}/.local/bin/qpdf"))).find(|q| std::process::Command::new(q).arg("--version").output().is_ok())?;
    let out = file.with_extension("qdf.pdf");
    let mut args = vec!["--qdf".to_string(), "--object-streams=disable".into(), "--decrypt".into()];
    if let Some(pw) = password {
        args.push(format!("--password={pw}"));
    }
    args.extend([s(file).to_string(), s(&out).to_string()]);
    let o = std::process::Command::new(q).args(&args).output().unwrap();
    assert!(o.status.code().is_some_and(|c| c == 0 || c == 3), "qpdf --qdf: {}", String::from_utf8_lossy(&o.stderr));
    std::fs::read(out).ok()
}

/// Redacting "SECRET" (bookmarks and metadata included) leaves it nowhere: not in the text, not in
/// the file's bytes, not in any stream decompressed; no thumbnail, alternate text or XFA left;
/// qpdf finds the file sound; an encrypted file stays encrypted.
#[test]
fn redact_leaves_nothing_behind() {
    let d = tmp("redact-leaks");
    let f = d.join("leaks.pdf");
    leak_fixture(&f);
    assert!(text_of(s(&f)).contains("SECRET"));
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&f), "--user-password-file", &password_file(&d, "pw"), "-o", s(&enc)]);
    for (input, pw) in [(&f, None), (&enc, Some("pw"))] {
        let pf = pw.map(|p| password_file(&d, p));
        let out = d.join(format!("red-{}.pdf", pw.is_some()));
        let mut args = vec!["redact", s(input), "--text", "SECRET", "--remove-hidden", "-o", s(&out)];
        if let Some(p) = &pf {
            args.extend(["--password-file", p.as_str()]);
        }
        let rep = json(&args);
        assert_eq!(rep["details"]["verification"]["verified"], true, "{rep}");
        let mut t = vec!["text", s(&out)];
        if let Some(p) = &pf {
            t.extend(["--password-file", p.as_str()]);
            assert!(!run(&["text", s(&out)]).status.success(), "the encrypted input came out decrypted");
        }
        let text = ok(&t);
        assert!(!text.contains("SECRET") && text.contains("public"), "{text}");
        let holds = |b: &[u8], n: &[u8]| b.windows(n.len()).any(|w| w == n);
        if pw.is_none() {
            assert!(!holds(&std::fs::read(&out).unwrap(), b"SECRET"), "the file's bytes hold SECRET");
        }
        if let Some(plain) = qpdf_plain(&out, pw) {
            for (what, needle) in [("SECRET", b"SECRET".as_slice()), ("a thumbnail", b"/Thumb"), ("alternate text", b"/ActualText"), ("alternate text", b"/Alt "), ("the XFA", b"/XFA")] {
                assert!(!holds(&plain, needle), "the decompressed file holds {what}");
            }
        }
        let mut fa = vec!["forms", s(&out)];
        if let Some(p) = &pf {
            fa.extend(["--password-file", p.as_str()]);
        }
        let forms = json(&fa);
        assert!(forms["fields"].as_array().is_none_or(|f| f.iter().all(|x| x["value"].is_null() || x["value"] == "")), "{forms}");
        qpdf_check_pw(s(&out), pw);
    }
}

#[test]
fn agent_surface() {
    let d = tmp("agent");
    let f = fixture(&d);
    let f = s(&f);
    let cmds = json(&["commands"]);
    let names: Vec<&str> = cmds["commands"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    for n in ["info", "text", "split", "merge", "redact", "batch", "mcp", "schema"] {
        assert!(names.contains(&n), "{n} missing");
    }
    // Every advertised output schema exists.
    for c in cmds["commands"].as_array().unwrap() {
        for o in c["outputs"].as_array().unwrap() {
            let sc = json(&["schema", o.as_str().unwrap()]);
            assert!(sc["type"].is_string() || sc["$schema"].is_string(), "{o}");
        }
    }
    let all = json(&["schema", "--all"]);
    assert!(all["reader.info/1"].is_object() && all["reader.error/1"].is_object());
    let plugin_schema = &all["reader.plugin/1"];
    assert!(plugin_schema.is_object());
    assert!(plugin_schema["properties"]["output"].is_object());
    assert!(plugin_schema["properties"]["api_version"].is_object());
    assert!(plugin_schema["properties"]["contributes"]["properties"]["selection_actions"].is_object());
    assert!(plugin_schema["properties"]["contributes"]["properties"]["signature_styles"].is_object());
    // Plugin: TOML manifest details in snake_case, text output, and the new capability code.
    let event = serde_json::json!({
        "action": "export-summary",
        "document": {"pages": 3, "page": 1, "width": 612.0, "height": 792.0, "title": "Fixture", "selection": ""}
    })
    .to_string();
    let plugin = json(&[
        "plugin",
        "inspector",
        "--event",
        &event,
        "--grant",
        "document.read",
        "--grant",
        "ui.surface",
        "--grant",
        "output.text",
    ]);
    assert_eq!(plugin["schema"], "reader.plugin/1");
    assert_eq!(plugin["api_version"], 1);
    assert_eq!(plugin["entry"], "main.js");
    assert!(plugin["capabilities"].as_array().unwrap().iter().any(|c| c == "output.text"));
    assert!(plugin["contributes"]["export_actions"].as_array().unwrap().iter().any(|a| a == "export-summary"));
    assert!(plugin["output"].as_str().unwrap().contains("3 pages"));
    // Batch: in order, ids kept, a bad job doesn't stop the rest.
    // Written with serde_json, which escapes the path (a Windows path's backslashes aren't JSON).
    let jobs = [
        serde_json::json!({"id": "a", "args": ["info", f, "--no-analysis"]}),
        serde_json::json!(["text", f, "-p", "9"]),
        serde_json::json!({"id": 7, "command": "search", "args": [f, "page"]}),
    ]
    .iter()
    .map(|j| j.to_string() + "\n")
    .collect::<String>();
    let o = run_stdin(&["batch"], jobs.as_bytes());
    let lines: Vec<serde_json::Value> = String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["id"], "a");
    assert_eq!(lines[0]["records"][0]["page_count"], 3);
    assert_eq!(lines[1]["exit"], 2);
    assert_eq!(lines[1]["error"]["error"]["code"], "page_out_of_range");
    assert_eq!(lines[2]["id"], 7);
    // "page" on pages 1 and 2, and both lines of the rotated page 3.
    assert_eq!(lines[2]["records"][0]["hit_count"], 4);
    // MCP: initialize, list tools, call one (with json, which agents pass and the command was
    // refused for, as given twice).
    // Then commands, a flag sent as "true", a dpi that isn't a number, an argument links hasn't, and
    // document's info.
    let msgs = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fonts","arguments":{"file":[f],"json":true}}}),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"commands","arguments":{}}}"#,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"links","arguments":{"file":f,"no_text":"true"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"render","arguments":{"file":f,"dpi":"high"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"links","arguments":{"file":f,"path":f}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"document","arguments":{"file":f,"op":"info"}}})
    );
    // Calls read and write only inside the server's root (security.rs has the rest).
    let o = run_stdin(&["mcp", "--root", s(&d)], msgs.as_bytes());
    let replies: Vec<serde_json::Value> = String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let by_id = |id: i64| replies.iter().find(|r| r["id"] == id).unwrap().clone();
    assert_eq!(by_id(1)["result"]["protocolVersion"], "2025-06-18");
    let tools = by_id(2)["result"]["tools"].as_array().unwrap().clone();
    assert!(tools.iter().any(|t| t["name"] == "split" && t["inputSchema"]["properties"]["every"].is_object()));
    // Each name once: annotations and forms were listed both as commands and as document tools,
    // and a call by the name only ever reached the document tool.
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert!(names.windows(2).all(|w| w[0] != w[1]), "a tool listed twice: {names:?}");
    // One name for the input file in every tool, and numbers typed as numbers: agents passed files
    // where file was asked, and a dpi of 110 was refused as not a string.
    assert!(tools.iter().all(|t| t["inputSchema"]["properties"].get("files").is_none()), "a tool names its input files");
    let render = tools.iter().find(|t| t["name"] == "render").unwrap();
    assert_eq!(render["inputSchema"]["properties"]["dpi"]["type"], "number");
    // One name a job: the commands content and document do as ops aren't tools of their own, nor
    // optimize (compress until it linearizes).
    for gone in ["runs", "edit-text", "images", "info", "outline", "attachments", "ocr", "optimize", "from-images"] {
        assert!(!names.contains(&gone), "{gone} listed");
    }
    assert_eq!(by_id(3)["result"]["isError"], false);
    assert_eq!(by_id(8)["result"]["structuredContent"]["pages"], 3);
    // commands lists the tools as served: the CLI's list named export's flags, and an agent called
    // the export tool with them.
    let index = by_id(4)["result"]["structuredContent"]["tools"].as_array().unwrap().clone();
    let export = index.iter().find(|t| t["name"] == "export").unwrap();
    assert!(export["args"]["op"].is_array() && export["args"]["file"].is_string(), "{export}");
    assert!(export["about"].as_str().unwrap().contains("Word"), "{export}");
    assert!(index.iter().all(|t| t["args"].get("files").is_none()));
    // "true" is a flag set, not one left out; a dpi of "high" is refused, saying what to send.
    assert_eq!(by_id(5)["result"]["isError"], false);
    let bad = by_id(6)["result"].clone();
    assert_eq!(bad["isError"], true);
    assert!(bad["content"][0]["text"].as_str().unwrap().contains("send dpi: 1.5"), "{bad}");
    let unknown = by_id(7)["result"].to_string();
    assert!(unknown.contains("has no argument `path`; it takes file"), "{unknown}");
}

/// `find`'s patterns find what they say and not what only looks like it (real forms of each,
/// and near misses: a bad check digit, a date that isn't one, digits inside a longer number), and
/// the ids it gives redact exactly those matches, nothing found after, and stop working once the
/// file changes.
#[test]
fn find_patterns_and_redact_by_id() {
    use lopdf::{Document, Object, Stream, dictionary};
    let d = tmp("find");
    let lines = [
        "Mail jane.doe@example.com or sales@mail.example.co.uk. Not user@localhost, a@b.c, john..doe@example.com",
        "Call +44 20 7946 0958, (555) 123-4567, 020 7946 0958 or +4915123456789. Not 1 000 000, 192.168.1.1, 123-45-6789",
        "IBAN DE89 3704 0044 0532 0130 00, NL91ABNA0417164300. Not DE89 3704 0044 0532 0130 01",
        "Card 4111 1111 1111 1111, 378282246310005. Not 4111 1111 1111 1112, 0000 0000 0000 0000",
        "On 2024-01-15, 15.01.2024, 1/15/24, 15 January 2024, Jan. 15, 2024. Not 31/02/2024, 13.13.2024, 1.2.3",
        "See https://example.com/a?b=1, www.example.org. Not report.pdf, https://nohost",
    ];
    let mut content = String::new();
    for (i, l) in lines.iter().enumerate() {
        content.push_str(&format!("BT /F1 8 Tf 30 {} Td ({}) Tj ET\n", 760 - 14 * i, l.replace('(', "\\(").replace(')', "\\)")));
    }
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let contents = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => contents, "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } } });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let f = d.join("patterns.pdf");
    doc.save(&f).unwrap();
    let found = |file: &Path, pattern: &str| -> Vec<String> {
        let v = json(&["find", s(file), "--pattern", pattern, "--detail", "text"]);
        v["matches"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap().to_string()).collect()
    };
    for (pattern, want) in [
        ("email", &["jane.doe@example.com", "sales@mail.example.co.uk"][..]),
        ("phone", &["+44 20 7946 0958", "(555) 123-4567", "020 7946 0958", "+4915123456789"]),
        ("iban", &["DE89 3704 0044 0532 0130 00", "NL91ABNA0417164300"]),
        ("card", &["4111 1111 1111 1111", "378282246310005"]),
        ("date", &["2024-01-15", "15.01.2024", "1/15/24", "15 January 2024", "Jan. 15, 2024"]),
        ("url", &["https://example.com/a?b=1", "www.example.org"]),
    ] {
        assert_eq!(found(&f, pattern), want, "{pattern}");
    }
    let ids: Vec<String> = json(&["find", s(&f), "--pattern", "email"])["matches"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect();
    let out = d.join("redacted.pdf");
    let mut args = vec!["redact", s(&f), "-o", s(&out)];
    for id in &ids {
        args.extend(["--id", id.as_str()]);
    }
    assert_eq!(json(&args)["details"]["verification"]["verified"], true);
    assert_eq!(json(&["find", s(&out), "--pattern", "email", "--detail", "count"])["count"], 0);
    assert_eq!(found(&out, "phone").len(), 4, "only the emails were redacted");
    let again = run(&["redact", s(&out), "--id", ids[0].as_str(), "-o", s(&d.join("again.pdf"))]);
    assert!(!again.status.success() && String::from_utf8_lossy(&again.stderr).contains("before the document changed"), "an id outlived its file");
}

/// Calls an agent makes at once on one file each land: the MCP server runs them on its workers,
/// and edits in place each read the file, changed it and wrote it back over the others' (eight
/// pages added, five kept), or failed their check on the pages another had just written.
#[test]
fn mcp_in_place_calls_at_once_each_land() {
    let d = tmp("mcp-at-once");
    let f = fixture(&d);
    let mut msgs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
    ];
    for id in 2..10 {
        msgs.push(serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"pages","arguments":{"op":"insert_blank","file":s(&f),"before":1,"count":1,"in_place":true}}}).to_string());
    }
    let o = run_stdin(&["mcp", "--root", s(&d)], format!("{}\n", msgs.join("\n")).as_bytes());
    let replies: Vec<serde_json::Value> = String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    for id in 2..10 {
        let r = replies.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("no reply to {id}"));
        assert_eq!(r["result"]["isError"], false, "{r}");
    }
    assert_eq!(json(&["info", s(&f)])["page_count"], 11);
}

/// `render FILE.pdf out.png` takes the trailing image path as -o, a lone image path says how to
/// call it, and the top-level help names edit-image's --replace and points forms and form at
/// each other.
#[test]
fn render_trailing_output_and_help_discovery() {
    let d = tmp("render-trailing");
    let f = fixture(&d);
    let f = s(&f);
    let out = d.join("out.png");
    ok(&["render", "-p", "1", f, s(&out)]);
    assert!(std::fs::read(&out).unwrap().starts_with(b"\x89PNG"));
    // -o still works, and a sheet with no -o still renders to it.
    let explicit = d.join("explicit.png");
    ok(&["render", "-p", "1", f, "-o", s(&explicit)]);
    assert!(explicit.exists());
    let o = run(&["render", "-p", "1", "missing.png"]);
    assert!(!o.status.success(), "a lone image path was read as a PDF");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("give the input first"), "{err}");
    let help = ok(&["--help"]).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("--replace"), "edit-image's --replace isn't in the help: {help}");
    assert!(help.contains("use `form` to add") && help.contains("use `forms` to inspect"), "{help}");
}

#[test]
fn split_and_render_refuse_colliding_outputs_before_writing() {
    let d = tmp("output-collisions");
    let input = fixture(&d);
    let parts = d.join("part-{start}.pdf");
    let o = run(&["split", s(&input), "--ranges", "1;1-2", "-o", s(&parts)]);
    assert_eq!(o.status.code(), Some(2));
    assert!(!d.join("part-1.pdf").exists());

    let pages = d.join("page-{page}.png");
    let sheet = d.join("page-2.png");
    let o = run(&["render", s(&input), "--thumbnail", "32", "-o", s(&pages), "--sheet", s(&sheet)]);
    assert_eq!(o.status.code(), Some(2));
    assert!(!d.join("page-1.png").exists());
    assert!(!sheet.exists());

    let many = d.join("many");
    std::fs::create_dir(&many).unwrap();
    let first = many.join("first.pdf");
    let second = many.join("second.pdf");
    std::fs::copy(&input, &first).unwrap();
    std::fs::copy(&input, &second).unwrap();
    let pattern = many.join("{stem}-page-{page}.png");
    for sheet in [many.join("first-page-1.png"), many.join("second-page-1.png")] {
        let o = run(&["render", s(&first), s(&second), "--thumbnail", "32", "-o", s(&pattern), "--sheet", s(&sheet)]);
        assert_eq!(o.status.code(), Some(2));
        assert!(!many.join("first-page-1.png").exists());
        assert!(!many.join("second-page-1.png").exists());
        assert!(!sheet.exists());
    }

    let original = std::fs::read(&input).unwrap();
    let dotted = d.join(".").join(input.file_name().unwrap());
    let o = run(&["rotate", s(&input), s(&dotted), "--in-place", "--degrees", "90"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(std::fs::read(&input).unwrap() == original);

    #[cfg(unix)] {
        let other = d.join("alias.pdf");
        std::fs::copy(&input, &other).unwrap();
        let dir = input.with_extension("");
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&dir, d.join("alias")).unwrap();
        let pattern = d.join("{stem}/copy.pdf");
        let o = run(&["rotate", s(&input), s(&other), "-o", s(&pattern)]);
        assert_eq!(o.status.code(), Some(2));
        assert!(!dir.join("copy.pdf").exists());

        let png = d.join("{stem}/page-{page}.png");
        let o = run(&["render", s(&input), s(&other), "--thumbnail", "32", "-o", s(&png)]);
        assert_eq!(o.status.code(), Some(2));
        assert!(!dir.join("page-1.png").exists());
    }
}

#[test]
fn render_preserves_its_input() {
    let d = tmp("render-input");
    let input = d.join("page-2.pdf");
    std::fs::rename(fixture(&d), &input).unwrap();
    let original = std::fs::read(&input).unwrap();
    // The second page's expanded name, or the contact sheet, would replace the PDF.
    for (flag, target) in [("-o", d.join("page-{page}.pdf")), ("--sheet", input.clone())] {
        let o = run(&["render", s(&input), "--thumbnail", "32", flag, s(&target), "--json"]);
        assert_eq!(o.status.code(), Some(2));
        let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
        assert_eq!(err["error"]["code"], "would_overwrite_input");
        assert!(std::fs::read(&input).unwrap() == original);
        assert!(!d.join("page-1.pdf").exists());
    }
}

#[test]
fn batch_outputs_refuse_equal_stems_before_writing() {
    let d = tmp("batch-stems");
    let first = d.join("résumé.pdf");
    let second = d.join(if cfg!(target_os = "macos") {
        "other/RE\u{301}SUME\u{301}.pdf"
    } else if cfg!(windows) {
        "other/RÉSUMÉ.pdf"
    } else {
        "other/résumé.PDF"
    });
    let out = d.join("out");
    std::fs::create_dir(d.join("other")).unwrap();
    std::fs::create_dir(&out).unwrap();
    std::fs::write(&first, pdf_with_figure(0)).unwrap();
    std::fs::write(&second, pdf_with_figure(255)).unwrap();
    let pdf = out.join("{stem}.pdf");
    let png = out.join("{stem}-{page}.png");
    for args in [
        vec!["export", "--to", "txt", "-o", s(&out)],
        vec!["render", "--thumbnail", "32", "-o", s(&png)],
        vec!["images", "--extract", s(&out)],
        vec!["rotate", "-o", s(&pdf)],
        vec!["compress", "-o", s(&pdf)],
        vec!["pdfa", "-o", s(&pdf)],
    ] {
        let o = run(&[args.as_slice(), &[s(&first), s(&second), "--json"]].concat());
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
        assert_eq!(err["error"]["code"], "invalid_argument");
        assert!(std::fs::read_dir(&out).unwrap().next().is_none());
    }
}

#[test]
fn export_folder_preserves_its_inputs() {
    let d = tmp("export-input");
    let first = fixture(&d);
    // A PDF can already have the name the exporter derives inside the folder.
    let second = d.join("second.txt");
    std::fs::copy(&first, &second).unwrap();
    let o = run(&["export", s(&first), s(&second), "--to", "txt", "-o", s(&d), "--json"]);
    assert_eq!(o.status.code(), Some(2));
    let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert_eq!(err["error"]["code"], "would_overwrite_input");
    assert!(std::fs::read(&second).unwrap() == std::fs::read(&first).unwrap());
    assert!(!first.with_extension("txt").exists());
}

fn pdf_with_figure(gray: u8) -> Vec<u8> {
    pdf_bytes(&[
        b"<</Type /Catalog /Pages 2 0 R>>".to_vec(),
        b"<</Type /Pages /Kids [3 0 R] /Count 1>>".to_vec(),
        b"<</Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources <</XObject <</X 5 0 R>>>>>>".to_vec(),
        stream_obj("", b"q 100 0 0 100 50 50 cm /X Do Q\n"),
        stream_obj("/Type /XObject /Subtype /Image /Width 40 /Height 40 /ColorSpace /DeviceGray /BitsPerComponent 8", &vec![gray; 40 * 40]),
    ])
}

#[test]
fn export_markdown_images_keep_previous_exports_intact() {
    let d = tmp("export-images-shared");
    let export = |name: &str, gray, images: &Path| {
        let input = d.join(format!("{name}.pdf"));
        let out = d.join(name);
        std::fs::write(&input, pdf_with_figure(gray)).unwrap();
        let result = json(&["export", s(&input), "--to", "md", "-o", s(&out), "--images-dir", s(images)]);
        let link = result["images"][0].as_str().unwrap();
        assert!(std::fs::read_to_string(out).unwrap().contains(&format!("]({link})")));
        d.join(link)
    };
    let images = d.join("assets");
    let first = export("first.md", 127, &images);
    let pixels = std::fs::read(&first).unwrap();
    let second = export("second.md", 255, &images);
    assert_eq!(std::fs::read(first).unwrap(), pixels);
    assert_ne!(std::fs::read(&second).unwrap(), pixels);
    assert_eq!(export("second.md", 255, &images), second);

    // The Markdown output itself can occupy the first generated image name.
    let image = export("image-5.png", 127, &d);
    assert!(std::fs::read(image).unwrap().starts_with(b"\x89PNG"));
}

#[test]
fn markdown_links_to_a_sibling_image_folder() {
    let d = tmp("export-images-sibling");
    let input = d.join("doc.pdf");
    std::fs::write(&input, pdf_with_figure(127)).unwrap();
    let out = d.join("docs/out.md");
    std::fs::create_dir(d.join("docs")).unwrap();
    let images = d.join("figures #1");
    let result = json(&["export", s(&input), "--to", "md", "-o", s(&out), "--images-dir", s(&images)]);
    let link = result["images"][0].as_str().unwrap();
    assert!(out.parent().unwrap().join(link).is_file());
    assert!(std::fs::read_to_string(out).unwrap().contains("](../figures%20%231/image-5.png)"));

    #[cfg(unix)] {
        let docs = d.join("real/sub/docs");
        std::fs::create_dir_all(&docs).unwrap();
        let link_dir = d.join("link");
        std::os::unix::fs::symlink(&docs, &link_dir).unwrap();
        let out = link_dir.join("out.md");
        let images = d.join("linked figures");
        let result = json(&["export", s(&input), "--to", "md", "-o", s(&out), "--images-dir", s(&images)]);
        let link = result["images"][0].as_str().unwrap();
        assert!(out.parent().unwrap().join(link).is_file());
        assert!(std::fs::read_to_string(out).unwrap().contains("](../../../linked%20figures/image-5.png)"));
    }
}

#[test]
fn export_markdown_images_preserve_input() {
    let d = tmp("export-images-input");
    let pdf = pdf_with_figure(255);
    let images = d.join("out_images");
    std::fs::create_dir_all(&images).unwrap();
    let input = images.join("image-5.png");
    std::fs::write(&input, &pdf).unwrap();
    let out = d.join("out.md");
    let o = run(&["export", s(&input), "--to", "md", "-o", s(&out), "--json"]);
    assert_eq!(o.status.code(), Some(2));
    let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert_eq!(err["error"]["code"], "would_overwrite_input");
    assert!(std::fs::read(&input).unwrap() == pdf);
    assert!(!out.exists());

    #[cfg(unix)] {
        let doc = d.join("doc.pdf");
        std::fs::write(&doc, &pdf).unwrap();
        let sym = d.join("sym_images");
        std::fs::create_dir_all(&sym).unwrap();
        std::os::unix::fs::symlink("../doc.pdf", sym.join("image-5.png")).unwrap();
        let out = d.join("sym.md");
        let o = run(&["export", s(&doc), "--to", "md", "-o", s(&out), "--json"]);
        assert_eq!(o.status.code(), Some(2));
        let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
        assert_eq!(err["error"]["code"], "would_overwrite_input");
        assert!(std::fs::read(&doc).unwrap() == pdf);
        assert!(!out.exists());
    }

    let o = run(&["export", s(&input), "--to", "md", "--images", "dir", "--images-dir", s(&images), "--json"]);
    assert_eq!(o.status.code(), Some(2));
    let err: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert_eq!(err["error"]["code"], "would_overwrite_input");
    assert!(std::fs::read(&input).unwrap() == pdf);
}

#[test]
fn incomplete_render_fails_before_writing() {
    let d = tmp("incomplete-render");
    let input = d.join("page.pdf");
    let out = d.join("page.png");
    let pdf = pdf_bytes(&[
        b"<</Type /Catalog /Pages 2 0 R>>".to_vec(),
        b"<</Type /Pages /Kids [3 0 R] /Count 1>>".to_vec(),
        b"<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources <</XObject <</X 5 0 R>>>>>>".to_vec(),
        stream_obj("", &b"q 50 0 0 50 0 0 cm /X Do Q\n".repeat(125)),
        stream_obj("/Type /XObject /Subtype /Image /Width 30000 /Height 30000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode", b"a"),
    ]);
    std::fs::write(&input, pdf).unwrap();
    let o = run(&["render", s(&input), "-o", s(&out)]);
    assert_eq!(o.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&o.stderr).contains("render_failed"));
    assert!(!out.exists());
    let o = run(&["render", s(&input), "--json", "-o", "-"]);
    assert_eq!(o.status.code(), Some(6));
    assert!(o.stdout.is_empty());
}
#[test]
fn arabic_rtl_text_and_diacritic_insensitive_search() {
    use std::fmt::Write as _;
    let d = tmp("arabic-rtl");
    let input = d.join("arabic.pdf");
    let hex_utf16 = |s: &str| {
        let mut out = String::new();
        for u in s.encode_utf16() {
            let _ = write!(out, "{u:04X}");
        }
        out
    };
    let vis = |s: &str| -> String { s.chars().rev().collect() };
    let content = format!(
        "BT /F1 12 Tf 1 0 0 1 450 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 417 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 370 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 351 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 311 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 220 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 201 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 161 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 121 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 120 180 Tm <{}> Tj ET\n",
        hex_utf16(&vis("استخدمنا")),
        hex_utf16("3.12"),
        hex_utf16("Python"),
        hex_utf16(&vis("مع")),
        hex_utf16(&vis("مكتبة")),
        hex_utf16("transformers"),
        hex_utf16(&vis("في")),
        hex_utf16(&vis("مشروع")),
        hex_utf16(&vis("تثبّت")),
        hex_utf16(&vis("الكتابَ على الطاولةِ")),
    );
    let pdf = pdf_bytes(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /TestArabic /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode /Identity-H >>".to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /DW 600 >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /TestArabic /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 >>".to_vec(),
        stream_obj("", content.as_bytes()),
    ]);
    std::fs::write(&input, pdf).unwrap();

    let o = run(&["text", s(&input)]);
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8(o.stdout).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "استخدمنا Python 3.12 مع مكتبة transformers في مشروع تثبّت");

    let o = run(&["search", s(&input), "الكتاب", "--json"]);
    assert_eq!(o.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["hits"].as_array().map(|a| a.len()), Some(1));
    assert_eq!(v["hits"][0]["text"], "الكتابَ");
}

/// A one-page PDF of Helvetica text lines on separate baselines, each line a separate content
/// stream operation.
fn simple_text_pdf(d: &Path, name: &str, lines: &[&str]) -> std::path::PathBuf {
    let mut content = String::new();
    for (i, line) in lines.iter().enumerate() {
        content.push_str(&format!("BT /F1 12 Tf 20 {} Td ({line}) Tj ET\n", 700 - i * 20));
    }
    let bytes = pdf_bytes(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream_obj("", content.as_bytes()),
    ]);
    let f = d.join(name);
    std::fs::write(&f, bytes).unwrap();
    f
}

#[test]
fn text_lookups_through_cli_paths() {
    let d = tmp("text-lookups");
    // Page 1 text and links, page 2 text with no links.
    let page1 = "BT /F1 12 Tf 20 700 Td (First line) Tj ET\n\
                 BT /F1 12 Tf 20 680 Td (Second line) Tj ET\n\
                 BT /F1 12 Tf 20 640 Td (Duplicate me) Tj ET";
    let page2 = "BT /F1 12 Tf 20 700 Td (Page two text) Tj ET";
    let link = |rect: &str, n: usize| {
        format!(
            "<< /Type /Annot /Subtype /Link /Rect [{rect}] /Border [0 0 0] /A << /S /URI /URI (https://example.com/{n}) >> >>"
        )
    };
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >> /Contents 5 0 R /Annots [7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 12 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >> /Contents 13 0 R >>".to_vec(),
        stream_obj("", page1.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        link("20 670 300 715", 1).into_bytes(),
        link("20 630 300 655", 2).into_bytes(),
        link("20 630 300 655", 2).into_bytes(),
        link("20 690 200 715", 3).into_bytes(),
        link("20 100 100 120", 4).into_bytes(),
        link("250 250 250 250", 5).into_bytes(),
        stream_obj("", page2.as_bytes()),
    ];
    let f = d.join("links.pdf");
    std::fs::write(&f, pdf_bytes(&objs)).unwrap();

    let links = json(&["links", s(&f)]);
    assert_eq!(links["schema"], "reader.links/1");
    assert_eq!(links["count"], 6);
    let rows = links["links"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|l| l["page"] == 1), "{links}");
    assert_eq!(rows[1]["rect"], rows[2]["rect"]);
    let texts: Vec<Option<&str>> = rows.iter().map(|l| l.get("text").and_then(|t| t.as_str())).collect();
    assert_eq!(
        texts,
        vec![
            Some("First line Second line"),
            Some("Duplicate me"),
            Some("Duplicate me"),
            Some("First line"),
            None,
            None,
        ],
        "{links}"
    );

    let text_pages = json_lines(&["text", s(&f), "--detail", "words"]);
    assert_eq!(text_pages.len(), 2);
    let line_texts: Vec<&str> = text_pages[0]["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect();
    assert_eq!(line_texts, ["First line", "Second line", "Duplicate me"]);
    let line_words: Vec<Vec<&str>> = text_pages[0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap()).collect())
        .collect();
    assert_eq!(line_words, vec![vec!["First", "line"], vec!["Second", "line"], vec!["Duplicate", "me"]]);
    assert_eq!(text_pages[1]["lines"][0]["text"], "Page two text");

    let words_pages = json_lines(&["words", s(&f)]);
    assert_eq!(words_pages.len(), 2);
    let words: Vec<&str> = words_pages[0]["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap()).collect();
    assert_eq!(words, ["First", "line", "Second", "line", "Duplicate", "me"]);
    let words2: Vec<&str> = words_pages[1]["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap()).collect();
    assert_eq!(words2, ["Page", "two", "text"]);

    // Two distinct invisible lines in non-JSON TSV mode: the reused buffer is cleared per line.
    let mut hidden_content = String::new();
    for (y, line) in [(200, "first hidden"), (100, "second hidden")] {
        hidden_content.push_str(&format!("BT 3 Tr /F1 12 Tf 20 {y} Td ({line}) Tj ET\n"));
    }
    let hidden_bytes = pdf_bytes(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream_obj("", hidden_content.as_bytes()),
    ]);
    let hidden_f = d.join("hidden-tsv.pdf");
    std::fs::write(&hidden_f, hidden_bytes).unwrap();
    let out = ok(&["hidden", s(&hidden_f)]);
    let rows: Vec<Vec<&str>> = out.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows[0], ["page", "x0", "y0", "x1", "y1", "reason", "text"]);
    assert_eq!(rows.len(), 3, "{out}");
    assert_eq!(rows[1][5], "invisible");
    assert_eq!(rows[2][5], "invisible");
    assert_eq!(rows[1][6], "first hidden");
    assert_eq!(rows[2][6], "second hidden");

    // textdiff: one changed line and one changed hyphenated line.
    let a = simple_text_pdf(&d, "a.pdf", &["Title", "Old value", "Unchanged", "hyphen-", "Tail"]);
    let b = simple_text_pdf(&d, "b.pdf", &["Title", "New value", "Unchanged", "hyphenated-", "Tail"]);
    let o = run(&["textdiff", s(&a), s(&b), "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let diff: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(diff["schema"], "reader.textdiff/1");
    assert_eq!(diff["identical"], false);
    assert_eq!(diff["lines_a"], 5);
    assert_eq!(diff["lines_b"], 5);
    let changes = diff["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{diff}");
    assert_eq!(changes[0]["op"], "replace");
    assert_eq!(changes[0]["a"]["lines"], serde_json::json!(["Old value"]));
    assert_eq!(changes[0]["b"]["lines"], serde_json::json!(["New value"]));
    assert_eq!(changes[1]["op"], "replace");
    assert_eq!(changes[1]["a"]["lines"], serde_json::json!(["hyphen-"]));
    assert_eq!(changes[1]["b"]["lines"], serde_json::json!(["hyphenated-"]));
}

#[test]
fn stream_trailing_space_and_unreadable_object_cli_end_to_end() {
    let d = tmp("stream-space-cli");
    let make_pdf = |sep: &[u8], label: &str| -> Vec<u8> {
        let body = format!("BT /F1 24 Tf 40 90 Td ({label}) Tj ET");
        let mut stm = format!("<< /Length {} >>\nstream", body.len()).into_bytes();
        stm.extend_from_slice(sep);
        stm.extend_from_slice(body.as_bytes());
        stm.extend_from_slice(b"\nendstream");
        pdf_bytes(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stm,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ])
    };

    // 1. Space after `stream` keyword: text, repair, convert, and merge all preserve content.
    let space = d.join("space.pdf");
    let other = d.join("other.pdf");
    std::fs::write(&space, make_pdf(b" \n", "Hello")).unwrap();
    std::fs::write(&other, make_pdf(b"\n", "Other")).unwrap();

    assert!(ok(&["text", s(&space)]).contains("Hello"));
    let check_ok = run(&["repair", s(&space), "--check"]);
    assert_eq!(check_ok.status.code(), Some(0), "{}", String::from_utf8_lossy(&check_ok.stdout));
    assert!(String::from_utf8_lossy(&check_ok.stdout).contains("damaged:   no"));

    let repaired = d.join("repaired.pdf");
    ok(&["repair", s(&space), "-o", s(&repaired)]);
    assert!(ok(&["text", s(&repaired)]).contains("Hello"));

    let converted = d.join("converted.pdf");
    ok(&["convert", s(&space), "-o", s(&converted)]);
    assert!(ok(&["text", s(&converted)]).contains("Hello"));

    let merged = d.join("merged.pdf");
    ok(&["merge", s(&space), s(&other), "-o", s(&merged)]);
    let merged_text = ok(&["text", s(&merged)]);
    assert!(merged_text.contains("Hello") && merged_text.contains("Other"), "{merged_text:?}");

    // 2. Genuinely unreadable referenced stream in xref: repair --check exits 1 and flags damaged;
    // repair -o, repair --in-place, convert, and merge all refuse instead of dropping content.
    let broken = d.join("broken.pdf");
    let broken_bytes = make_pdf(b"BAD", "Secret");
    std::fs::write(&broken, &broken_bytes).unwrap();

    let check_bad = run(&["repair", s(&broken), "--check"]);
    assert_eq!(check_bad.status.code(), Some(1), "stdout: {} stderr: {}", String::from_utf8_lossy(&check_bad.stdout), String::from_utf8_lossy(&check_bad.stderr));
    let check_out = String::from_utf8_lossy(&check_bad.stdout);
    assert!(check_out.contains("damaged:   yes"), "{check_out}");
    assert!(check_out.contains("lost:      1 object(s) referred to but not readable"), "{check_out}");

    let bad_repaired = d.join("bad-repaired.pdf");
    let rep_out = run(&["repair", s(&broken), "-o", s(&bad_repaired)]);
    assert_eq!(rep_out.status.code(), Some(4), "repair -o must refuse dropping unreadable object: {}", String::from_utf8_lossy(&rep_out.stderr));
    assert!(String::from_utf8_lossy(&rep_out.stderr).contains("4 0 R"), "{}", String::from_utf8_lossy(&rep_out.stderr));
    assert!(!bad_repaired.exists(), "refused repair -o must not write output");

    let ip_out = run(&["repair", s(&broken), "--in-place"]);
    assert_eq!(ip_out.status.code(), Some(4), "repair --in-place must refuse dropping unreadable object: {}", String::from_utf8_lossy(&ip_out.stderr));
    assert_eq!(std::fs::read(&broken).unwrap(), broken_bytes, "repair --in-place must leave input untouched");

    let bad_conv = d.join("bad-converted.pdf");
    let conv_out = run(&["convert", s(&broken), "-o", s(&bad_conv)]);
    assert_eq!(conv_out.status.code(), Some(4), "convert must refuse dropping unreadable object: {}", String::from_utf8_lossy(&conv_out.stderr));
    assert!(String::from_utf8_lossy(&conv_out.stderr).contains("4 0 R"), "{}", String::from_utf8_lossy(&conv_out.stderr));
    assert!(!bad_conv.exists(), "refused convert must not write output");

    let bad_merge = d.join("bad-merged.pdf");
    let merge_out = run(&["merge", s(&broken), s(&other), "-o", s(&bad_merge)]);
    assert_eq!(merge_out.status.code(), Some(4), "merge must refuse dropping unreadable object: {}", String::from_utf8_lossy(&merge_out.stderr));
    assert!(String::from_utf8_lossy(&merge_out.stderr).contains("4 0 R"), "{}", String::from_utf8_lossy(&merge_out.stderr));
    assert!(!bad_merge.exists(), "refused merge must not write output");
}

#[test]
fn ocr_auto_skips_engine_for_native_text_pages() {
    let d = tmp("ocr-auto-lazy");
    let f = fixture(&d);
    let f = s(&f);
    let empty_models = d.join("no-models");
    std::fs::create_dir_all(&empty_models).unwrap();
    let models = s(&empty_models);

    // Native-text pages have no ocr_regions: --ocr auto never loads an OCR engine, so it succeeds
    // even without models and matches --ocr off across text, export, words, search and ocr.
    assert_eq!(ok(&["text", f, "--ocr", "auto", "--models", models, "--engine", "paddle"]), ok(&["text", f]));
    assert_eq!(ok(&["export", f, "--to", "md", "--ocr", "auto", "--models", models, "--engine", "paddle"]), ok(&["export", f, "--to", "md"]));
    assert_eq!(ok(&["words", f, "--ocr", "auto", "--models", models, "--engine", "paddle"]), ok(&["words", f]));
    assert_eq!(ok(&["search", f, "Hello", "--ocr", "auto", "--models", models, "--engine", "paddle"]), ok(&["search", f, "Hello"]));
    let pages = json_lines(&["ocr", f, "--models", models, "--engine", "paddle"]);
    assert_eq!(pages.len(), 3);
    assert!(pages.iter().all(|p| p["word_count"] == 0 && p["engine"] == "" && p["regions"].as_array().unwrap().is_empty()));

    // --ocr force still loads the engine and fails when the requested engine has no models.
    let forced = run(&["text", f, "--ocr", "force", "--models", models, "--engine", "paddle"]);
    assert_eq!(forced.status.code(), Some(6), "forced OCR must still require an engine: {}", String::from_utf8_lossy(&forced.stderr));

    // A full-page scanned image (no text) has an ocr_region, so --ocr auto still loads the engine.
    let scan = d.join("scan.pdf");
    std::fs::write(
        &scan,
        pdf_bytes(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >>".to_vec(),
            stream_obj("", b"q 200 0 0 200 0 0 cm /Im0 Do Q"),
            jpeg_image(64, 80, &grain(64, 1)),
        ]),
    )
    .unwrap();
    let scanned = run(&["text", s(&scan), "--ocr", "auto", "--models", models, "--engine", "paddle"]);
    assert_eq!(scanned.status.code(), Some(6), "scanned page under --ocr auto must still require an engine: {}", String::from_utf8_lossy(&scanned.stderr));

    // MCP document ocr with no explicit pages skips loading an engine on native-text PDFs.
    let msgs = format!(
        "{}\n{}\n{}\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document","arguments":{"file":f,"op":"ocr"}}})
    );
    let mut cmd = std::process::Command::new(bin());
    cmd.args(["mcp", "--root", s(&d)])
        .env("READER_OCR_MODELS", &empty_models)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), msgs.as_bytes()).unwrap();
    drop(child.stdin.take());
    let mcp_out = child.wait_with_output().unwrap();
    assert!(mcp_out.status.success(), "{}", String::from_utf8_lossy(&mcp_out.stderr));
    let replies: Vec<serde_json::Value> = String::from_utf8(mcp_out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let ocr_reply = replies.iter().find(|r| r["id"] == 2).unwrap();
    assert_eq!(ocr_reply["result"]["isError"], false, "{ocr_reply}");
    assert_eq!(ocr_reply["result"]["structuredContent"]["recognised"], serde_json::json!([]));
}

#[test]
fn visual_diff_inferred_page_pairing() {
    let d = tmp("diff-page-pairing");
    let make_pdf = |pages: &[&[u8]]| -> Vec<u8> {
        // Object 1: Catalog, 2: Pages, 3: first page, 4: first stream, ...
        let mut objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            Vec::new(),
        ];
        let mut kids = Vec::new();
        for body in pages {
            let page_id = objs.len() + 1;
            let stm_id = page_id + 1;
            kids.push(format!("{page_id} 0 R"));
            objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {stm_id} 0 R >>").into_bytes());
            objs.push(stream_obj("", body));
        }
        objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()).into_bytes();
        pdf_bytes(&objs)
    };

    let p1 = b"0.2 0.4 0.8 rg 20 20 80 80 re f";
    let p2 = b"0.8 0.2 0.2 rg 100 100 80 80 re f";
    let two = d.join("two.pdf");
    let one = d.join("one.pdf");
    std::fs::write(&two, make_pdf(&[p1, p2])).unwrap();
    std::fs::write(&one, make_pdf(&[p1])).unwrap();

    // 1. Non-monotonic inferred pairing (`--pages 2,1`, A=2, B=1): keep the missing B slot
    //    at index 0 instead of shifting B page 1 into A page 2's pair.
    let img_pat = d.join("d{page}.png");
    let o = run(&["diff", "--json", "--schema", "1", "--dpi", "36", "--pages", "2,1", "-o", s(&img_pat), s(&two), s(&one)]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["identical"], false);
    let pages = doc["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2, "{doc}");
    assert_eq!(pages[0]["page_a"], 2);
    assert!(pages[0].get("page_b").is_none(), "{doc}");
    assert_eq!(pages[0]["changed"], true);
    assert_eq!(pages[0]["size_differs"], true);
    assert_eq!(pages[0]["image"], s(&d.join("d2.png")));
    assert_eq!(pages[1]["page_a"], 1);
    assert_eq!(pages[1]["page_b"], 1);
    assert_eq!(pages[1]["changed"], false);
    assert!(pages[1].get("image").is_none(), "{doc}");
    assert!(d.join("d2.png").exists());
    assert!(!d.join("d1.png").exists());

    // Human-readable output reports page 2 as only in A and does not cross-pair page 2 / 1.
    let h = run(&["diff", "--dpi", "36", "--pages", "2,1", s(&two), s(&one)]);
    assert_eq!(h.status.code(), Some(1), "{}", String::from_utf8_lossy(&h.stderr));
    let hout = String::from_utf8_lossy(&h.stdout);
    assert!(hout.contains("page 2 (only in A)"), "{hout}");
    assert!(!hout.contains("page 2 / 1"), "{hout}");
    assert!(!hout.contains("page 1 (only in A)"), "{hout}");

    // Reverse range `--pages 2-1` follows the same inferred pairing.
    let rev = run(&["diff", "--json", "--schema", "1", "--dpi", "36", "--pages", "2-1", s(&two), s(&one)]);
    assert_eq!(rev.status.code(), Some(1), "{}", String::from_utf8_lossy(&rev.stderr));
    let rev_doc: serde_json::Value = serde_json::from_slice(&rev.stdout).unwrap();
    let rev_pages = rev_doc["pages"].as_array().unwrap();
    assert_eq!(rev_pages.len(), 2, "{rev_doc}");
    assert_eq!(rev_pages[0]["page_a"], 2);
    assert!(rev_pages[0].get("page_b").is_none(), "{rev_doc}");
    assert_eq!(rev_pages[1]["page_a"], 1);
    assert_eq!(rev_pages[1]["page_b"], 1);
    assert_eq!(rev_pages[1]["changed"], false);

    // 2. Ascending range (`--pages 1-2`, A=2, B=1): (1,1) then (2, missing).
    let asc = run(&["diff", "--json", "--schema", "1", "--dpi", "36", "--pages", "1-2", s(&two), s(&one)]);
    assert_eq!(asc.status.code(), Some(1), "{}", String::from_utf8_lossy(&asc.stderr));
    let asc_doc: serde_json::Value = serde_json::from_slice(&asc.stdout).unwrap();
    let asc_pages = asc_doc["pages"].as_array().unwrap();
    assert_eq!(asc_pages.len(), 2, "{asc_doc}");
    assert_eq!(asc_pages[0]["page_a"], 1);
    assert_eq!(asc_pages[0]["page_b"], 1);
    assert_eq!(asc_pages[0]["changed"], false);
    assert_eq!(asc_pages[1]["page_a"], 2);
    assert!(asc_pages[1].get("page_b").is_none(), "{asc_doc}");
    assert_eq!(asc_pages[1]["changed"], true);

    // 3. Explicit `--pages-b 1` still pairs positionally: (2,1) then (1, missing).
    let exp = run(&["diff", "--json", "--schema", "1", "--dpi", "36", "--pages", "2,1", "--pages-b", "1", s(&two), s(&one)]);
    assert_eq!(exp.status.code(), Some(1), "{}", String::from_utf8_lossy(&exp.stderr));
    let exp_doc: serde_json::Value = serde_json::from_slice(&exp.stdout).unwrap();
    let exp_pages = exp_doc["pages"].as_array().unwrap();
    assert_eq!(exp_pages.len(), 2, "{exp_doc}");
    assert_eq!(exp_pages[0]["page_a"], 2);
    assert_eq!(exp_pages[0]["page_b"], 1);
    assert_eq!(exp_pages[0]["changed"], true);
    assert_eq!(exp_pages[1]["page_a"], 1);
    assert!(exp_pages[1].get("page_b").is_none(), "{exp_doc}");
    assert_eq!(exp_pages[1]["changed"], true);

    // 4. `--pages all` and empty `--pages ""` include trailing B pages when B is longer (A=1, B=2).
    for spec in ["all", ""] {
        let all = run(&["diff", "--json", "--schema", "1", "--dpi", "36", "--pages", spec, s(&one), s(&two)]);
        assert_eq!(all.status.code(), Some(1), "spec={spec:?}: {}", String::from_utf8_lossy(&all.stderr));
        let all_doc: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
        let all_pages = all_doc["pages"].as_array().unwrap();
        assert_eq!(all_pages.len(), 2, "spec={spec:?}: {all_doc}");
        assert_eq!(all_pages[0]["page_a"], 1);
        assert_eq!(all_pages[0]["page_b"], 1);
        assert_eq!(all_pages[0]["changed"], false);
        assert!(all_pages[1].get("page_a").is_none(), "spec={spec:?}: {all_doc}");
        assert_eq!(all_pages[1]["page_b"], 2);
        assert_eq!(all_pages[1]["changed"], true);
    }
}
