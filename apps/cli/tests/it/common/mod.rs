//! Test helpers: the binary (its name read from Cargo.toml) and fixture PDFs built in code.

use lopdf::{Dictionary, Document, Object, Stream, StringFormat, dictionary};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub fn bin() -> PathBuf {
    let manifest = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let after = manifest.split("[[bin]]").nth(1).expect("[[bin]] section");
    let name = after.lines().find_map(|l| l.trim().strip_prefix("name = ")).expect("bin name").trim_matches('"').to_string();
    let exe = std::env::current_exe().unwrap();
    // target/<profile>/deps/<test>-<hash> -> target/<profile>/<bin>
    exe.parent().unwrap().parent().unwrap().join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

pub fn run(args: &[&str]) -> Output {
    Command::new(bin()).args(args).output().expect("run the binary")
}

pub fn run_stdin(args: &[&str], stdin: &[u8]) -> Output {
    use std::io::Write;
    let mut c = Command::new(bin()).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(stdin).unwrap();
    c.wait_with_output().unwrap()
}

pub fn ok(args: &[&str]) -> String {
    let o = run(args);
    assert!(o.status.success(), "{args:?} failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

pub fn json(args: &[&str]) -> serde_json::Value {
    let mut a = args.to_vec();
    a.push("--json");
    let s = ok(&a);
    serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("{args:?}: not one JSON document ({e}): {s}"))
}

pub fn json_lines(args: &[&str]) -> Vec<serde_json::Value> {
    let mut a = args.to_vec();
    a.push("--json");
    ok(&a).lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

pub fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("reader-cli-tests-{}", std::process::id())).join(name);
    // A process id comes back: a dead run's files under it would say "is there already".
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn text_stream(lines: &[(f64, f64, f64, &str)]) -> Stream {
    let mut s = String::new();
    for (x, y, size, t) in lines {
        s.push_str(&format!("BT /F1 {size} Tf {x} {y} Td ({t}) Tj ET\n"));
    }
    s.push_str("0.2 0.4 0.8 rg 72 100 200 20 re f\n");
    Stream::new(Dictionary::new(), s.into_bytes())
}

/// A three-page document: text, a link, a highlight, a text field, an outline, an attachment,
/// metadata, and a rotated third page.
pub fn fixture(dir: &Path) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let c1 = doc.add_object(text_stream(&[(72.0, 700.0, 24.0, "Hello World"), (72.0, 660.0, 12.0, "Second line 123-45-6789 here"), (72.0, 640.0, 12.0, "Go to page two")]));
    let c2 = doc.add_object(text_stream(&[(72.0, 700.0, 18.0, "Page two"), (72.0, 600.0, 12.0, "Name:")]));
    let c3 = doc.add_object(text_stream(&[(72.0, 700.0, 18.0, "Page three"), (72.0, 680.0, 12.0, "Rotated page")]));
    let (p1, p2, p3) = (doc.new_object_id(), doc.new_object_id(), doc.new_object_id());
    let link = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![70.into(), 636.into(), 160.into(), 652.into()],
        "Border" => vec![0.into(), 0.into(), 0.into()],
        "Dest" => vec![Object::Reference(p2), "XYZ".into(), 0.into(), 792.into(), Object::Null],
    });
    let uri = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![70.into(), 696.into(), 200.into(), 722.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/") },
    });
    let hl = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Highlight", "Rect" => vec![70.into(), 656.into(), 300.into(), 672.into()],
        "QuadPoints" => vec![72.into(), 672.into(), 200.into(), 672.into(), 72.into(), 656.into(), 200.into(), 656.into()],
        "Contents" => Object::string_literal("check this"), "T" => Object::string_literal("Reviewer"), "C" => vec![1.into(), 1.into(), 0.into()],
    });
    let field = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("name"),
        "V" => Object::string_literal("Ada"), "Rect" => vec![120.into(), 595.into(), 300.into(), 615.into()], "P" => Object::Reference(p2),
    });
    for (id, contents, annots, extra) in [
        (p1, c1, vec![Object::Reference(link), Object::Reference(uri), Object::Reference(hl)], None),
        (p2, c2, vec![Object::Reference(field)], None),
        (p3, c3, vec![], Some(90)),
    ] {
        let mut d = dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => contents, "Resources" => resources };
        if !annots.is_empty() {
            d.set("Annots", Object::Array(annots));
        }
        if let Some(r) = extra {
            d.set("Rotate", Object::Integer(r));
        }
        doc.objects.insert(id, Object::Dictionary(d));
    }
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 3, "Kids" => vec![p1.into(), p2.into(), p3.into()] }));
    let (o_root, o1, o2) = (doc.new_object_id(), doc.new_object_id(), doc.new_object_id());
    doc.objects.insert(o1, Object::Dictionary(dictionary! { "Title" => Object::string_literal("Intro"), "Parent" => o_root, "Next" => o2, "Dest" => vec![Object::Reference(p1), "Fit".into()] }));
    doc.objects.insert(o2, Object::Dictionary(dictionary! { "Title" => Object::string_literal("Two"), "Parent" => o_root, "Prev" => o1, "Dest" => vec![Object::Reference(p2), "Fit".into()] }));
    doc.objects.insert(o_root, Object::Dictionary(dictionary! { "Type" => "Outlines", "First" => o1, "Last" => o2, "Count" => 2 }));
    let ef = doc.add_object(Stream::new(dictionary! { "Type" => "EmbeddedFile", "Subtype" => "text/plain", "Params" => dictionary! { "Size" => 3 } }, b"hi\n".to_vec()));
    let fs = doc.add_object(dictionary! { "Type" => "Filespec", "F" => Object::string_literal("hello.txt"), "UF" => Object::string_literal("hello.txt"), "EF" => dictionary! { "F" => ef } });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id, "Outlines" => o_root,
        "PageLayout" => Object::Name(b"TwoPageRight".to_vec()), "ViewerPreferences" => dictionary! { "Direction" => Object::Name(b"R2L".to_vec()) },
        "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(field)] },
        "Names" => dictionary! { "EmbeddedFiles" => dictionary! { "Names" => vec![Object::String(b"hello.txt".to_vec(), StringFormat::Literal), Object::Reference(fs)] } },
    });
    let info = doc.add_object(dictionary! { "Title" => Object::string_literal("Fixture"), "Author" => Object::string_literal("Tests") });
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    let path = dir.join("fixture.pdf");
    doc.save(&path).unwrap();
    path
}

/// The fixture with a signature field that has a value (a stand-in signature, not a valid one).
pub fn signed_fixture(dir: &Path) -> PathBuf {
    let path = fixture(dir);
    let mut doc = Document::load(&path).unwrap();
    let sig = doc.add_object(dictionary! { "Type" => "Sig", "Filter" => "Adobe.PPKLite", "SubFilter" => "adbe.pkcs7.detached", "Contents" => Object::String(vec![0u8; 64], StringFormat::Hexadecimal) });
    let pages = doc.get_pages();
    let p1 = pages[&1];
    let field = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "T" => Object::string_literal("sig"), "V" => sig, "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()], "P" => p1 });
    let cat = doc.catalog_mut().unwrap();
    let mut af = cat.get(b"AcroForm").unwrap().as_dict().unwrap().clone();
    let mut fields = af.get(b"Fields").unwrap().as_array().unwrap().clone();
    fields.push(Object::Reference(field));
    af.set("Fields", Object::Array(fields));
    af.set("SigFlags", 3);
    cat.set("AcroForm", Object::Dictionary(af));
    let p = dir.join("signed.pdf");
    doc.save(&p).unwrap();
    p
}

/// A PDF made of these objects in order (1-based), written by the test itself rather than by
/// the writer it checks.
pub fn pdf_bytes(objs: &[Vec<u8>]) -> Vec<u8> {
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
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// A stream object: `dict` without its `<< >>`, its `/Length` filled in.
pub fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
    [format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(), data, b"\nendstream"].concat()
}

/// `px` (a `side` x `side` RGB image) as JPEG bytes.
pub fn jpeg_data(side: u32, quality: u8, px: &[u8]) -> Vec<u8> {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, quality).encode(px, side as u16, side as u16, jpeg_encoder::ColorType::Rgb).unwrap();
    jpeg
}

/// A JPEG image XObject of `px`, as it sits in a page's resources.
pub fn jpeg_image(side: u32, quality: u8, px: &[u8]) -> Vec<u8> {
    let jpeg = jpeg_data(side, quality, px);
    stream_obj(&format!("/Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"), &jpeg)
}

/// `side` x `side` RGB pixels with a fixed pseudo-random grain of their own `seed`; a high
/// quality JPEG of them weighs enough for the old and new pixels to show in a file's size.
pub fn grain(side: u32, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (0..side * side)
        .flat_map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = state >> 24 & 63;
            [(i % side * 180 / side + n) as u8, (i / side * 180 / side + n) as u8, (100 + n) as u8]
        })
        .collect()
}

/// A password in a file of this user's only, as --password-file takes it.
pub fn password_file(dir: &std::path::Path, pw: &str) -> String {
    let p = dir.join(format!("pw-{pw}"));
    std::fs::write(&p, format!("{pw}
")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    p.to_str().unwrap().to_string()
}
