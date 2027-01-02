//! Redaction must remove what's under an area from every place a PDF keeps it, not only from the
//! page's text and images (the security review's H-4). One fixture per channel, with the secret
//! really in that channel; each is redacted and saved, then the channel is read back.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, Op, SaveOptions, redact};
use reader_ops::pdf::{Obj, Source};
use reader_ops::Bytes;
use std::sync::Arc;

const SECRET: &[u8] = b"SECRET";

/// An object's body: a dictionary or other value as written.
fn obj(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// A stream object: `dict` (without /Length) and its data, uncompressed.
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// A PDF of `objs` (object 1 the catalog), with `trailer` added to the trailer dictionary.
fn build(objs: &[Vec<u8>], trailer: &str) -> Vec<u8> {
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
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// One 200 x 200 page (object 3) drawing `content` (object 4) with Helvetica as /F1 (object 5)
/// and `resources` added; `catalog` and `page` add to those dictionaries; `more` are objects 6...
fn page_doc(catalog: &str, page: &str, resources: &str, content: &[u8], more: Vec<Vec<u8>>, trailer: &str) -> Vec<u8> {
    let mut objs = vec![
        obj(&format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>")),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> {resources} >> {page} >>")),
        stream("", content),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
    ];
    objs.extend(more);
    build(&objs, trailer)
}

/// "SECRET" at (20, 150) and "public" at (20, 50), 20 pt.
const TEXT: &str = "BT /F1 20 Tf 20 150 Td (SECRET) Tj 0 -100 Td (public) Tj ET";

/// The areas over every "SECRET" on page 1, as the CLI and the app mark search hits.
fn secret_areas(bytes: &[u8], password: Option<&str>) -> Vec<(usize, Vec<[f64; 4]>)> {
    let doc = Document::from_bytes(bytes.to_vec(), password).unwrap();
    let tp = doc.text_page(0).unwrap();
    let rects: Vec<[f64; 4]> = tp.find("SECRET", Default::default()).iter().flat_map(|h| tp.range_rects(h.start..h.end)).map(|r| [r.x0 as f64 - 0.5, r.y0 as f64 - 0.5, r.x1 as f64 + 0.5, r.y1 as f64 + 0.5]).collect();
    assert!(!rects.is_empty(), "the fixture shows SECRET");
    vec![(0, rects)]
}

/// What a redaction is told: the areas, the text found under them (for the channels that hold
/// text elsewhere: form values, outline titles, metadata), whether to remove what holds it.
struct Ask<'a> {
    password: Option<&'a str>,
    areas: Vec<(usize, Vec<[f64; 4]>)>,
    terms: Vec<String>,
    remove_hidden: bool,
    fill: Option<[f64; 3]>,
}

impl<'a> Ask<'a> {
    fn new(areas: Vec<(usize, Vec<[f64; 4]>)>) -> Self {
        Ask { password: None, areas, terms: vec!["SECRET".into()], remove_hidden: true, fill: None }
    }
}

/// Redact as the CLI and the app do (images under the areas found, then the operation), and save.
fn redact_save(bytes: &[u8], a: &Ask) -> reader_core::Result<Vec<u8>> {
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), a.password, None)?;
    let images = redact::images_under(&d, &a.areas)?;
    d.apply(Op::Redact { areas: a.areas.clone(), images, fill: a.fill, terms: a.terms.clone(), remove_hidden: a.remove_hidden })?;
    d.to_bytes(&SaveOptions::default())
}

/// Every string and every decoded stream of `bytes`, one after another: what anyone can read
/// out of the file with a PDF library.
fn scan(bytes: &[u8], password: Option<&str>) -> Vec<u8> {
    fn walk(o: &Obj, out: &mut Vec<u8>) {
        match o {
            Obj::Str(s) | Obj::Name(s) => {
                out.extend_from_slice(s);
                out.push(b'\n');
            }
            Obj::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Obj::Dict(d) => d.iter().for_each(|(_, v)| walk(v, out)),
            Obj::Stream(s) => s.dict.iter().for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let src = Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), password, 0).unwrap();
    let mut out = Vec::new();
    for num in 1..src.trailer.size.max(1) {
        let Some(o) = src.get(num, 0) else { continue };
        walk(&o, &mut out);
        if matches!(o, Obj::Stream(_)) {
            out.extend(src.decoded(num, 0).unwrap_or_default());
            out.push(b'\n');
        }
    }
    out
}

fn holds(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Where "SECRET" was found: the leak, shown.
fn leaks(bytes: &[u8], password: Option<&str>) -> Vec<String> {
    let all = scan(bytes, password);
    all.split(|b| *b == b'\n').filter(|l| holds(l, SECRET)).map(|l| String::from_utf8_lossy(&l[..l.len().min(80)]).into_owned()).collect()
}

/// The saved page's pixel at a page point (1 px per point).
fn pixel(bytes: &[u8], password: Option<&str>, x: u32, y: u32) -> [u8; 3] {
    let doc = Document::from_bytes(bytes.to_vec(), password).unwrap();
    let b = doc.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap();
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

/// The first page's dictionary in a saved file.
fn page_dict(bytes: &[u8], password: Option<&str>) -> (Source, reader_ops::pdf::Dict) {
    let src = Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), password, 0).unwrap();
    let p = src.page_refs()[0];
    let d = src.get_dict(p.num, p.gn).unwrap();
    (src, d)
}

// ---- 1. Page thumbnails ----

fn a_redacted_pages_thumbnail_goes() {
    // A 2 x 2 thumbnail: the miniature of the page as it was.
    let bytes = page_doc("", "/Thumb 6 0 R", "", TEXT.as_bytes(), vec![stream("/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", &[0, 255, 255, 0])], "");
    assert!(page_dict(&bytes, None).1.has(b"Thumb"));
    let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
    let (_, page) = page_dict(&out, None);
    assert!(!page.has(b"Thumb"), "the redacted page keeps its thumbnail: {:?}", page.get(b"Thumb"));
}

// ---- 2. Image soft masks ----

/// An 8 x 8 white image over the whole page whose soft mask is the secret: a diagonal.
fn masked_doc() -> Vec<u8> {
    let rgb = vec![255u8; 8 * 8 * 3];
    let alpha: Vec<u8> = (0..64).map(|i| if i % 8 == i / 8 { 255 } else { 0 }).collect();
    page_doc(
        "",
        "",
        "/XObject << /Im1 6 0 R >>",
        b"q 200 0 0 200 0 0 cm /Im1 Do Q",
        vec![
            stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 7 0 R", &rgb),
            stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8", &alpha),
        ],
        "",
    )
}

/// The page image's soft mask in a saved file (its pixels), if it has one.
fn smask_of(bytes: &[u8]) -> Option<Vec<u8>> {
    let (src, page) = page_dict(bytes, None);
    let res = match page.get(b"Resources")? {
        Obj::Ref(r) => src.get_dict(r.num, r.gn)?,
        Obj::Dict(d) => d.clone(),
        _ => return None,
    };
    let xo = match res.get(b"XObject")? {
        Obj::Ref(r) => src.get_dict(r.num, r.gn)?,
        Obj::Dict(d) => d.clone(),
        _ => return None,
    };
    let im = xo.iter().find_map(|(_, v)| match v {
        Obj::Ref(r) if src.get_dict(r.num, r.gn).is_some_and(|d| d.name(b"Subtype") == Some(b"Image")) => Some(*r),
        _ => None,
    })?;
    let Some(Obj::Ref(sm)) = src.get_dict(im.num, im.gn)?.get(b"SMask").cloned() else { return None };
    src.decoded(sm.num, sm.gn)
}

fn an_images_soft_mask_is_painted_too() {
    let bytes = masked_doc();
    // The left half of the page: the image's left four columns.
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[0.0, 0.0, 100.0, 200.0]])])).unwrap();
    let m = smask_of(&out).expect("the redacted image keeps its painted soft mask");
    assert_eq!(m.len(), 64, "8 x 8 gray");
    let left: Vec<u8> = (0..64).filter(|i| i % 8 < 4).map(|i| m[i]).collect();
    assert!(left.iter().all(|v| *v == left[0]), "the mask under the area still shows the shape: {left:?}");
}

/// An 8 x 8 white image over the whole page, no mask.
fn image_doc() -> Vec<u8> {
    page_doc("", "", "/XObject << /Im1 6 0 R >>", b"q 200 0 0 200 0 0 cm /Im1 Do Q", vec![stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[255u8; 8 * 8 * 3])], "")
}

// ---- 3. Vector graphics and outlined text ----

/// Under the area page-space (20, 20)-(120, 120): a filled square and a glyph-like outline, and a
/// line across it that goes on outside.
fn vector_doc() -> Vec<u8> {
    let content = b"0 g 30 130 40 40 re f 80 90 m 100 130 l 110 90 l h f 0 G 4 w 10 150 m 190 150 l S";
    page_doc("", "", "", content, vec![], "")
}

fn vector_graphics_under_an_area_are_removed() {
    let bytes = vector_doc();
    assert_eq!(pixel(&bytes, None, 50, 40), [0, 0, 0], "the square is drawn");
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[20.0, 20.0, 120.0, 120.0]])])).unwrap();
    // No box drawn (fill none): what's under the area is what's left in the file.
    assert_eq!(pixel(&out, None, 50, 40), [255, 255, 255], "the square is still in the file");
    assert_eq!(pixel(&out, None, 95, 90), [255, 255, 255], "the outline is still in the file");
    assert_eq!(pixel(&out, None, 60, 50), [255, 255, 255], "the line's part under the area is still in the file");
    // What's outside the area stays as it was.
    assert_eq!(pixel(&out, None, 160, 50), [0, 0, 0], "the line outside the area went too");
    assert_eq!(pixel(&out, None, 15, 50), [0, 0, 0], "the line outside the area went too");
}

/// Drawn through a transform, with a hole (even-odd), and a clipping path: the area's part goes,
/// the rest looks as it did, the hole still a hole.
fn transformed_paths_with_holes_and_clips_keep_their_outside() {
    // A ring, PDF x 40..120, y 40..120 (page y 80..160), the hole x 60..100; and a square clipped
    // to PDF (130..190, 20..80): page (130..190, 120..180).
    let content = b"q 2 0 0 2 0 0 cm 0 g 20 20 40 40 re 30 30 20 20 re f* Q q 130 20 60 60 re W n 0 g 0 0 200 200 re f Q";
    let bytes = page_doc("", "", "", content, vec![], "");
    assert_eq!(pixel(&bytes, None, 50, 120), [0, 0, 0]);
    assert_eq!(pixel(&bytes, None, 140, 150), [0, 0, 0]);
    // The ring's left part, and the clipped square's left half.
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[30.0, 70.0, 80.0, 170.0], [125.0, 110.0, 160.0, 190.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 50, 120), [255, 255, 255], "the ring under the area");
    assert_eq!(pixel(&out, None, 110, 120), [0, 0, 0], "the ring outside it");
    assert_eq!(pixel(&out, None, 90, 90), [0, 0, 0], "the ring's top band outside it");
    assert_eq!(pixel(&out, None, 90, 120), [255, 255, 255], "the hole");
    assert_eq!(pixel(&out, None, 140, 150), [255, 255, 255], "the clipped square under the area");
    assert_eq!(pixel(&out, None, 175, 150), [0, 0, 0], "the clipped square outside it");
    assert_eq!(pixel(&out, None, 100, 20), [255, 255, 255], "nothing drawn outside the clip");
}

// ---- 4. Form field values and XFA ----

/// A text field whose widget is under the area, another elsewhere whose value holds the redacted
/// text too, and the form's XFA, which holds it as well.
fn form_doc() -> Vec<u8> {
    page_doc(
        "/AcroForm << /Fields [6 0 R 7 0 R] /XFA 8 0 R >>",
        "/Annots [6 0 R 7 0 R]",
        "",
        TEXT.as_bytes(),
        vec![
            obj("<< /FT /Tx /T (name) /V (SECRET NAME) /DV (SECRET NAME) /Type /Annot /Subtype /Widget /Rect [18 140 120 172] /P 3 0 R >>"),
            obj("<< /FT /Tx /T (other) /V (also SECRET) /Type /Annot /Subtype /Widget /Rect [20 10 120 30] /P 3 0 R >>"),
            stream("", b"<xdp:xdp><xfa:datasets><data><name>SECRET NAME</name></data></xfa:datasets></xdp:xdp>"),
        ],
        "",
    )
}

fn form_values_and_xfa_holding_the_text_are_cleared() {
    let bytes = form_doc();
    let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    // Both fields counted: the one whose widget went, and the one whose value held the text.
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes.clone())), None, None).unwrap();
    let a = Ask::new(secret_areas(&bytes, None));
    let rep = match d.apply(Op::Redact { areas: a.areas, images: vec![], fill: None, terms: a.terms, remove_hidden: true }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    assert_eq!((rep.fields_cleared, rep.xfa_removed), (2, true));
}

// ---- 5. The structure tree and marked content ----

fn tagged_doc() -> Vec<u8> {
    let content = b"/P << /MCID 0 /ActualText (SECRET) >> BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj ET EMC BT /F1 20 Tf 20 50 Td (public) Tj ET";
    page_doc(
        "/StructTreeRoot 6 0 R /MarkInfo << /Marked true >>",
        "/StructParents 0",
        "",
        content,
        vec![
            obj("<< /Type /StructTreeRoot /K [7 0 R] >>"),
            obj("<< /Type /StructElem /S /P /P 6 0 R /Pg 3 0 R /K 0 /ActualText (SECRET) /Alt (a SECRET picture) /E (SECRET) >>"),
        ],
        "",
    )
}

fn structure_and_marked_content_text_is_stripped() {
    let bytes = tagged_doc();
    let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

// ---- 6. Outline titles ----

fn outlined_doc() -> Vec<u8> {
    page_doc(
        "/Outlines 6 0 R",
        "",
        "",
        TEXT.as_bytes(),
        vec![obj("<< /Type /Outlines /First 7 0 R /Last 7 0 R /Count 1 >>"), obj("<< /Title (The SECRET chapter) /Parent 6 0 R /Dest [3 0 R /Fit] >>")],
        "",
    )
}

fn outline_titles_holding_the_text_are_cleaned_when_asked() {
    let bytes = outlined_doc();
    let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

// ---- 7. Metadata ----

fn metadata_doc() -> Vec<u8> {
    page_doc(
        "/Metadata 7 0 R",
        "",
        "",
        TEXT.as_bytes(),
        vec![
            obj("<< /Title (SECRET report) /Author (Someone) >>"),
            stream("/Type /Metadata /Subtype /XML", b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF><rdf:Description><dc:title>SECRET report</dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"),
        ],
        "/Info 6 0 R",
    )
}

fn metadata_holding_the_text_is_cleaned_when_asked() {
    let bytes = metadata_doc();
    let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// Not asked to remove them, a redaction leaves bookmarks and metadata as they are and says which
/// hold the text, for the caller to warn about.
fn hidden_text_is_listed_when_not_removed() {
    // A bookmark and the metadata, both holding it.
    let objs = page_doc(
        "/Metadata 7 0 R /Outlines 8 0 R",
        "",
        "",
        TEXT.as_bytes(),
        vec![
            obj("<< /Title (SECRET report) /Author (Someone) >>"),
            stream("/Type /Metadata /Subtype /XML", b"<x:xmpmeta><dc:title>SECRET report</dc:title></x:xmpmeta>"),
            obj("<< /Type /Outlines /First 9 0 R /Last 9 0 R /Count 1 >>"),
            obj("<< /Title (The SECRET chapter) /Parent 8 0 R /Dest [3 0 R /Fit] >>"),
        ],
        "/Info 6 0 R",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(objs)), None, None).unwrap();
    let areas = secret_areas(&d.to_bytes(&SaveOptions::default()).unwrap(), None);
    let rep = match d.apply(Op::Redact { areas, images: vec![], fill: None, terms: vec!["secret".into()], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    let places: Vec<(&str, &str, bool)> = rep.hidden.iter().map(|h| (h.place.as_str(), h.name.as_str(), h.removed)).collect();
    assert_eq!(places, vec![("outline", "The SECRET chapter", false), ("info", "Title", false), ("xmp", "XMP", false)]);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None).len(), 3, "left as they were: {:?}", leaks(&out, None));
}

// ---- 7b. Annotations' text ----

/// A note away from the area, and a text box drawing its text, both saying "SECRET".
fn annotated_doc() -> Vec<u8> {
    page_doc(
        "",
        "/Annots [6 0 R 7 0 R]",
        "",
        TEXT.as_bytes(),
        vec![
            obj("<< /Type /Annot /Subtype /Text /Rect [160 10 180 30] /Contents (see SECRET) /T (SECRET desk) >>"),
            obj("<< /Type /Annot /Subtype /FreeText /Rect [100 60 190 80] /Contents (the SECRET plan) /DA (/Helv 10 Tf 0 g) /AP << /N 8 0 R >> >>"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 90 20]", b"BT /Helv 10 Tf 2 6 Td (the SECRET plan) Tj ET"),
        ],
        "",
    )
}

/// Annotations elsewhere on the page keep their place; the text they carry loses the redacted
/// text when asked, and is listed when not.
fn annotation_text_holding_the_text_is_cleaned_when_asked() {
    let bytes = annotated_doc();
    // Only the page's own "SECRET": the text box's, found in its appearance, would take it whole.
    let areas = vec![(0, secret_areas(&bytes, None)[0].1.iter().copied().filter(|r| r[0] < 50.0).collect::<Vec<_>>())];
    let out = redact_save(&bytes, &Ask::new(areas.clone())).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
    let rep = match d.apply(Op::Redact { areas, images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    let places: Vec<(&str, &str, bool)> = rep.hidden.iter().map(|h| (h.place.as_str(), h.name.as_str(), h.removed)).collect();
    assert_eq!(places, vec![("annotation", "Text on page 1", false), ("annotation", "FreeText on page 1", false)]);
}

// ---- 7c. /PieceInfo, layer names and page /Metadata ----

/// The catalog's and the page's /PieceInfo: application-private data, a string in the catalog and
/// a stream on the page.
fn piece_info_doc() -> Vec<u8> {
    page_doc(
        "/PieceInfo << /App << /LastModified (D:20200101000000Z) /Private (SECRET catalog note) >> >>",
        "/PieceInfo << /App << /Private 6 0 R >> >>",
        "",
        TEXT.as_bytes(),
        vec![stream("", b"SECRET page note")],
        "",
    )
}

fn piece_info_holding_the_text_is_listed_and_removed() {
    let bytes = piece_info_doc();
    let areas = secret_areas(&bytes, None);
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes.clone())), None, None).unwrap();
    let rep = match d.apply(Op::Redact { areas: areas.clone(), images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    let places: Vec<(&str, &str)> = rep.hidden.iter().filter(|h| h.place == "pieceinfo").map(|h| (h.place.as_str(), h.name.as_str())).collect();
    assert_eq!(places, vec![("pieceinfo", "PieceInfo"), ("pieceinfo", "PieceInfo on page 1")]);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert!(!leaks(&out, None).is_empty(), "left as they were when not asked to remove them");
    let out = redact_save(&bytes, &Ask::new(areas)).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// A layer whose name is the text, as an indirect string, listed in the default configuration's
/// order beside another indirect string.
fn named_layer_doc() -> Vec<u8> {
    page_doc(
        "/OCProperties << /OCGs [6 0 R] /D << /Order [6 0 R 8 0 R] >> >>",
        "",
        "",
        TEXT.as_bytes(),
        vec![obj("<< /Type /OCG /Name 7 0 R >>"), obj("(SECRET layer)"), obj("(SECRET order note)")],
        "",
    )
}

fn a_layer_named_with_the_text_is_listed_and_removed() {
    let bytes = named_layer_doc();
    let areas = secret_areas(&bytes, None);
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes.clone())), None, None).unwrap();
    let rep = match d.apply(Op::Redact { areas: areas.clone(), images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    assert!(rep.hidden.iter().any(|h| h.place == "ocg" && h.name == "SECRET layer"), "the layer's indirect name is reported: {:?}", rep.hidden);
    assert!(rep.hidden.iter().any(|h| h.place == "ocg" && h.name == "SECRET order note"), "the order's indirect string is reported: {:?}", rep.hidden);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert!(!leaks(&out, None).is_empty(), "left as it was when not asked to remove it");
    let out = redact_save(&bytes, &Ask::new(areas)).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// A page's own /Metadata, beside the document's.
fn page_metadata_doc() -> Vec<u8> {
    page_doc(
        "",
        "/Metadata 6 0 R",
        "",
        TEXT.as_bytes(),
        vec![stream("/Type /Metadata /Subtype /XML", b"<x:xmpmeta><dc:title>SECRET page</dc:title></x:xmpmeta>")],
        "",
    )
}

fn a_pages_own_metadata_holding_the_text_is_listed_and_removed() {
    let bytes = page_metadata_doc();
    let areas = secret_areas(&bytes, None);
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes.clone())), None, None).unwrap();
    let rep = match d.apply(Op::Redact { areas: areas.clone(), images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    assert!(rep.hidden.iter().any(|h| h.place == "page-xmp" && h.name == "XMP on page 1"), "the page's metadata is reported: {:?}", rep.hidden);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert!(!leaks(&out, None).is_empty(), "left as it was when not asked to remove it");
    let out = redact_save(&bytes, &Ask::new(areas)).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// A term under three letters is matched against too much unrelated text to sweep outside the
/// pages; it must be reported, never dropped without a trace.
fn an_outlined_doc_with_a_short_title() -> Vec<u8> {
    page_doc(
        "/Outlines 6 0 R",
        "",
        "",
        TEXT.as_bytes(),
        vec![obj("<< /Type /Outlines /First 7 0 R /Last 7 0 R /Count 1 >>"), obj("<< /Title (AB chapter) /Parent 6 0 R /Dest [3 0 R /Fit] >>")],
        "",
    )
}

fn a_short_term_is_reported_not_silently_dropped() {
    let bytes = an_outlined_doc_with_a_short_title();
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
    let rep = match d.apply(Op::Redact { areas: vec![(0, vec![[0.0, 0.0, 1.0, 1.0]])], images: vec![], fill: None, terms: vec!["AB".into()], remove_hidden: true }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("a report"),
    };
    assert_eq!(rep.short_terms, vec!["ab".to_string()], "a short term is reported, not silently dropped");
}

// ---- 8. Glyph positions ----

/// The page content of a saved file, all streams decoded and joined.
fn content_of(bytes: &[u8]) -> Vec<u8> {
    let (src, page) = page_dict(bytes, None);
    let parts = match page.get(b"Contents") {
        Some(Obj::Array(a)) => a.clone(),
        Some(o) => vec![o.clone()],
        None => vec![],
    };
    parts.iter().filter_map(|p| if let Obj::Ref(r) = p { src.decoded(r.num, r.gn) } else { None }).flatten().collect()
}

fn the_removed_words_width_isnt_kept_exactly() {
    // Two words the same length but not the same width (T is 611/1000 em in Helvetica, X 667):
    // once redacted, the files must not tell them apart.
    let doc = |w: &str| page_doc("", "", "", format!("BT /F1 20 Tf 20 150 Td ({w} public) Tj ET").as_bytes(), vec![], "");
    let out = |w: &str| {
        let bytes = doc(w);
        let doc = Document::from_bytes(bytes.clone(), None).unwrap();
        let tp = doc.text_page(0).unwrap();
        let rects: Vec<[f64; 4]> = tp.find(w, Default::default()).iter().flat_map(|h| tp.range_rects(h.start..h.end)).map(|r| [r.x0 as f64 - 0.5, r.y0 as f64 - 0.5, r.x1 as f64 + 0.5, r.y1 as f64 + 0.5]).collect();
        let a = Ask { fill: Some([0.0, 0.0, 0.0]), ..Ask::new(vec![(0, rects)]) };
        content_of(&redact_save(&bytes, &a).unwrap())
    };
    let (a, b) = (out("SECRET"), out("SECREX"));
    assert_eq!(String::from_utf8_lossy(&a), String::from_utf8_lossy(&b), "the redacted files differ by the removed word's width");
}

// ---- 9. Encrypted documents ----

/// `bytes` saved encrypted with the user password "pw".
fn encrypted(bytes: &[u8]) -> Vec<u8> {
    let d = edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap();
    let o = SaveOptions {
        encrypt: Some(reader_ops::pdf::crypt::EncryptOptions {
        user_password: "pw".into(),
        owner_password: "owner".into(),
        print: true,
        print_high_quality: true,
        modify: true,
        copy: false,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: true,
        }),
        ..Default::default()
    };
    d.to_bytes(&o).unwrap()
}

fn an_encrypted_documents_images_are_redacted() {
    let bytes = encrypted(&image_doc());
    let a = Ask { password: Some("pw"), ..Ask::new(vec![(0, vec![[0.0, 0.0, 100.0, 200.0]])]) };
    let out = redact_save(&bytes, &a).expect("redacting an encrypted document's image");
    assert_eq!(pixel(&out, Some("pw"), 10, 100), [0, 0, 0], "the image under the area is painted");
    assert_eq!(pixel(&out, Some("pw"), 150, 100), [255, 255, 255]);
}

/// Saved through `crypt::kept` (as the CLI's redact and the app save), an encrypted document stays
/// encrypted: the same user password opens it, and nothing opens it without one.
fn a_redacted_encrypted_document_stays_encrypted() {
    let bytes = encrypted(&image_doc());
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes)), Some("pw"), None).unwrap();
    let areas = vec![(0, vec![[0.0, 0.0, 100.0, 200.0]])];
    let images = redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let o = SaveOptions { encrypt: reader_ops::pdf::crypt::kept(d.source(0)).unwrap(), ..Default::default() };
    let out = d.to_bytes(&o).unwrap();
    assert!(Document::from_bytes(out.clone(), None).is_err(), "it opens without the password");
    assert_eq!(pixel(&out, Some("pw"), 10, 100), [0, 0, 0]);
    let src = Source::open(Arc::new(Bytes::Owned(out)), Some("pw"), 0).unwrap();
    assert_eq!(src.trailer.permissions.map(|p| p & (1 << 4)), Some(0), "copying stays forbidden");
}

/// A text layer added to a protected document (the browser's "Save as searchable PDF") keeps its
/// encryption and permissions: the save passes `crypt::kept`, as `ocr_web::write_searchable` does.
fn an_encrypted_documents_text_layer_is_saved_encrypted() {
    let bytes = encrypted(&image_doc());
    let mut d = edit::open(Arc::new(Bytes::Owned(bytes)), Some("pw"), None).unwrap();
    let words = vec![edit::LayerWord { text: "SECRET".into(), quad: [[20.0, 40.0], [60.0, 40.0], [60.0, 55.0], [20.0, 55.0]] }];
    d.apply(Op::AddTextLayer { page: 0, words }).unwrap();
    let o = SaveOptions { encrypt: reader_ops::pdf::crypt::kept(d.source(0)).unwrap(), new_file: true, ..Default::default() };
    let out = d.to_bytes(&o).unwrap();
    assert!(Document::from_bytes(out.clone(), None).is_err(), "the copy opens without the password: it was written decrypted");
    let reopened = Document::from_bytes(out.clone(), Some("pw")).unwrap();
    assert!(reopened.text_page(0).unwrap().text().contains("SECRET"), "the text layer is in the encrypted copy");
    let src = Source::open(Arc::new(Bytes::Owned(out)), Some("pw"), 0).unwrap();
    assert_eq!(src.trailer.permissions.map(|p| p & (1 << 4)), Some(0), "copying stays forbidden");
}

// ---- Audit item 7: what the first fixes didn't reach ----

/// One 200 x 200 page with the whole resources dictionary given (`resources`, its body), Helvetica
/// as object 5, `more` as objects 6...
fn page_res(resources: &str, content: &[u8], more: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << {resources} >> >>")),
        stream("", content),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
    ];
    objs.extend(more);
    build(&objs, "")
}

/// The area over "SECRET" drawn at (20, 150), 20 pt.
const OVER_SECRET: [f64; 4] = [15.0, 25.0, 110.0, 60.0];

/// A form XObject drawing the text: the redaction draws a copy without it, but the original stays
/// in the page's resources, and so in the file.
fn a_redacted_forms_original_goes() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /XObject << /Fm0 6 0 R >>",
        b"/Fm0 Do BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET")],
    );
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// A form in resources two pages inherit from their parent: redacted on page 1, it stays for page 2
/// when page 2 draws it, and leaves the file when it doesn't.
fn a_shared_forms_original_stays_only_for_another_page_that_draws_it() {
    let two = |second: &[u8]| {
        build(
            &[
                obj("<< /Type /Catalog /Pages 2 0 R >>"),
                obj("<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> /XObject << /Fm0 6 0 R >> >> >>"),
                obj("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
                stream("", b"/Fm0 Do BT /F1 20 Tf 20 50 Td (public) Tj ET"),
                obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
                obj("<< /Type /Page /Parent 2 0 R /Contents 8 0 R >>"),
                stream("", second),
            ],
            "",
        )
    };
    let text = |b: &[u8], p: usize| Document::from_bytes(b.to_vec(), None).unwrap().text_page(p).unwrap().text();
    let shown = two(b"/Fm0 Do");
    let out = redact_save(&shown, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert!(!text(&out, 0).contains("SECRET") && text(&out, 1).contains("SECRET"), "page 2 still draws the form");
    let unused = two(b"BT /F1 20 Tf 20 50 Td (other) Tj ET");
    let out = redact_save(&unused, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    assert!(text(&out, 1).contains("other"));
}

/// A Type 3 glyph is a little content stream: one drawn far from its advance width (a square
/// glyph 10 pt wide in the text, 100 pt drawn) reaches into an area its centre isn't in.
fn a_type3_glyph_reaching_into_an_area_is_cut() {
    let bytes = page_res(
        "/Font << /F1 5 0 R /T3 6 0 R >>",
        b"BT /T3 100 Tf 20 20 Td (a) Tj ET",
        vec![
            obj("<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /sq 7 0 R >> /Encoding << /Type /Encoding /Differences [97 /sq] >> /FirstChar 97 /LastChar 97 /Widths [100] >>"),
            stream("", b"100 0 0 0 1000 1000 d1 0 0 1000 1000 re f"),
        ],
    );
    // The square: PDF (20..120, 20..120), page y 80..180.
    assert_eq!(pixel(&bytes, None, 85, 115), [0, 0, 0]);
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[60.0, 90.0, 115.0, 140.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 85, 115), [255, 255, 255], "the glyph under the area is still in the file");
    assert_eq!(pixel(&out, None, 30, 170), [0, 0, 0], "the glyph outside the area went too");
}

/// A tiling pattern's cell holds the text; a fill across the area paints it: the cell's stream
/// stays in the file.
fn a_tiling_patterns_cell_under_an_area_goes() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Pattern << /P1 6 0 R >>",
        b"/Pattern cs /P1 scn 0 120 200 60 re f BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![stream(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 200 200] /XStep 200 /YStep 200 /Resources << /Font << /F1 5 0 R >> >>",
            b"0 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET 150 130 30 30 re f",
        )],
    );
    assert_eq!(pixel(&bytes, None, 165, 55), [0, 0, 0], "the cell's square shows");
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    assert_eq!(pixel(&out, None, 165, 55), [0, 0, 0], "the pattern outside the area went too");
}

/// The same pattern, painting only the fill across the area: it goes from the file.
fn a_tiling_pattern_painting_only_under_an_area_goes() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Pattern << /P1 6 0 R >>",
        b"/Pattern cs /P1 scn 0 120 200 60 re f 0 g BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![stream(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 200 200] /XStep 200 /YStep 200 /Resources << /Font << /F1 5 0 R >> >>",
            b"0 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET 150 130 30 30 re f",
        )],
    );
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    assert_eq!(pixel(&out, None, 165, 55), [0, 0, 0], "the pattern outside the area went too");
    assert_eq!(pixel(&out, None, 60, 40), [255, 255, 255], "the area is blank");
}

/// A soft mask's group (an ExtGState's /SMask /G) holds the text: the fill it masks shows the
/// text's shape, and the group's stream keeps the text itself.
fn a_soft_mask_groups_text_under_an_area_goes() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R >>",
        b"q /GS1 gs 0 g 0 0 200 200 re f Q BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![
            obj("<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 7 0 R >> >>"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Font << /F1 5 0 R >> >>", b"1 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        ],
    );
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
}

/// Forms nested 14 deep (the redactor reads 12): the innermost one's square under the area stays.
fn forms_nested_deeper_than_twelve_are_cut() {
    let mut more = Vec::new();
    for k in 0..14 {
        let content = if k == 13 { b"0 g 30 30 140 60 re f".to_vec() } else { format!("/X{} Do", k + 1).into_bytes() };
        let res = if k == 13 { String::new() } else { format!("/Resources << /XObject << /X{} {} 0 R >> >>", k + 1, 7 + k) };
        more.push(stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 200 200] {res}"), &content));
    }
    let bytes = page_res("/Font << /F1 5 0 R >> /XObject << /X0 6 0 R >>", b"/X0 Do", more);
    // The square: PDF (30..170, 30..90), page y 110..170.
    assert_eq!(pixel(&bytes, None, 75, 140), [0, 0, 0]);
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[50.0, 120.0, 100.0, 160.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 75, 140), [255, 255, 255], "the square under the area is still in the file");
    assert_eq!(pixel(&out, None, 150, 140), [0, 0, 0], "the square outside the area went too");
}

/// An axial shading clipped to a rectangle across the area: the clipping path is cut like any
/// path, so the shading isn't painted there. (Doesn't leak on main: kept as a guard.)
fn an_axial_shading_clipped_across_an_area_isnt_painted_there() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Shading << /Sh0 6 0 R >>",
        b"q 30 30 140 60 re W n /Sh0 sh Q",
        vec![obj("<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 200 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0] /N 1 >> >>")],
    );
    assert_eq!(pixel(&bytes, None, 75, 140), [0, 0, 0]);
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[50.0, 120.0, 100.0, 160.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 75, 140), [255, 255, 255], "the shading under the area is still painted");
    assert_eq!(pixel(&out, None, 150, 140), [0, 0, 0], "the shading outside the area went too");
}

/// An axial shading painted with `sh` and no clipping path of its own: it covers the page, the
/// area included.
fn an_unclipped_shading_under_an_area_is_cut() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Shading << /Sh0 6 0 R >>",
        b"/Sh0 sh",
        vec![obj("<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 200 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0] /N 1 >> >>")],
    );
    assert_eq!(pixel(&bytes, None, 75, 140), [0, 0, 0]);
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[50.0, 120.0, 100.0, 160.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 75, 140), [255, 255, 255], "the shading under the area is still painted");
    assert_eq!(pixel(&out, None, 150, 40), [0, 0, 0], "the shading outside the area went too");
}

/// A mesh shading (free-form triangles: data, a picture of anything) under the area.
fn a_mesh_shading_under_an_area_is_cut() {
    // One black triangle, PDF (30,30) (170,30) (100,90).
    let tri = [0u8, 30, 30, 0, 0, 170, 30, 0, 0, 100, 90, 0];
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Shading << /Sh1 6 0 R >>",
        b"/Sh1 sh",
        vec![stream("/ShadingType 4 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 255 0 255 0 1]", &tri)],
    );
    assert_eq!(pixel(&bytes, None, 100, 150), [0, 0, 0]);
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![[70.0, 120.0, 130.0, 165.0]])])).unwrap();
    assert_eq!(pixel(&out, None, 100, 150), [255, 255, 255], "the triangle under the area is still painted");
    assert_eq!(pixel(&out, None, 45, 166), [0, 0, 0], "the triangle outside the area went too");
}

/// On a page turned 90 degrees, the picture standing for what couldn't be cut lands where it was
/// drawn from: outside the area the page looks as it did.
fn a_picture_lands_where_it_was_drawn_from_on_a_turned_page() {
    let tri = [0u8, 30, 30, 0, 0, 170, 30, 0, 0, 100, 90, 0];
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Rotate 90 /Contents 4 0 R /Resources << /Shading << /Sh1 5 0 R >> >> >>"),
            stream("", b"/Sh1 sh"),
            stream("/ShadingType 4 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 255 0 255 0 1]", &tri),
        ],
        "",
    );
    // Turned, the page is 300 x 200; the triangle lies along its left edge.
    let area = [10.0, 60.0, 80.0, 110.0];
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![area])])).unwrap();
    let draw = |b: &[u8]| {
        let doc = Document::from_bytes(b.to_vec(), None).unwrap();
        let bm = doc.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap();
        move |x: i64, y: i64| bm.data[((y * bm.width as i64 + x) * 4) as usize]
    };
    let (a, b) = (draw(&bytes), draw(&out));
    let mut shown = 0;
    for x in (3..297).step_by(5) {
        for y in (3..197).step_by(5) {
            let inside = x as f64 >= area[0] - 1.0 && x as f64 <= area[2] + 1.0 && y as f64 >= area[1] - 1.0 && y as f64 <= area[3] + 1.0;
            if inside {
                assert_eq!(b(x, y), 255, "inside the area at {x},{y}");
                continue;
            }
            // Away from the triangle's edges (where a picture's anti-aliasing differs from the
            // path's), the page is as it was.
            let flat = (-2..=2).all(|dx| (-2..=2).all(|dy| a(x + dx, y + dy) == a(x, y)));
            if flat {
                assert_eq!(b(x, y), a(x, y), "outside the area at {x},{y}");
                shown += (a(x, y) == 0) as usize;
            }
        }
    }
    assert!(shown > 20, "the triangle shows outside the area ({shown} points)");
}

/// Marked content whose properties are named in the resources (/Properties): their /ActualText
/// keeps the text.
fn named_marked_content_properties_lose_their_text() {
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Properties << /MC0 << /ActualText (SECRET) >> >>",
        b"/Span /MC0 BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj ET EMC BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![],
    );
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new());
    // Alternate text that doesn't hold the redacted text, on a span that lost its glyphs: it goes
    // too (it stood for them).
    let bytes = page_res(
        "/Font << /F1 5 0 R >> /Properties << /MC0 << /ActualText (stands for it) >> >>",
        b"/Span /MC0 BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj ET EMC BT /F1 20 Tf 20 50 Td (public) Tj ET",
        vec![],
    );
    let out = redact_save(&bytes, &Ask { terms: vec![], ..Ask::new(vec![(0, vec![OVER_SECRET])]) }).unwrap();
    assert!(!holds(&scan(&out, None), b"stands for it"));
}

/// Spoofed `/ActualText` (Latin replacement, inserted spaces/punctuation, combining marks,
/// invisible format chars, fake RTL, or soft hyphen) cannot hide drawn `SECRET` from
/// search-to-redact.
fn spoofed_actual_text_cannot_hide_secret_from_search_and_redaction() {
    for actual in [
        "(Hello)",
        "(S E C R E T)",
        "(S.E.C.R.E.T)",
        "(secret)",
        "<FEFF0053030100450043005200450054>",
        "<FEFF0053206200450043005200450054>",
        "<FEFF06270644>",
        "<FEFF200C>",
        "<FEFF00AD>",
    ] {
        let content = format!(
            "/Span << /ActualText {actual} >> BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj ET EMC BT /F1 20 Tf 20 50 Td (public) Tj ET"
        );
        let bytes = page_res("/Font << /F1 5 0 R >>", content.as_bytes(), vec![]);
        let areas = secret_areas(&bytes, None);
        assert!(!areas.is_empty(), "spoofed /ActualText {actual} hid SECRET from search");
        let out = redact_save(&bytes, &Ask::new(areas)).unwrap();
        assert_eq!(leaks(&out, None), Vec::<String>::new(), "SECRET leaked with /ActualText {actual}");
    }
}

/// H-4 (security review): every channel a redacted secret leaked through, one case each.
/// L-2 (security review): codes counted on past `u32::MAX` wrapped to 0 (a panic where overflow is
/// checked): a font's /Widths from /FirstChar 4294967295, and a CID font's /W list from
/// 4294967295, gave the text's codes widths the viewer doesn't use (3000, 60 pt a glyph at 20),
/// so only "SE" was under the area and "CRET" stayed in the file. A Type 3 font's /Differences
/// from 4294967295 counted the same way.
fn codes_counted_past_u32_max_dont_move_the_text() {
    let wide = "3000 ".repeat(256);
    let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0000> <00FF> <0000> endbfrange endcmap CMapName currentdict /CMap defineresource pop end end";
    let cid_text = b"BT /F2 20 Tf 20 150 Td <005300450043005200450054> Tj 0 -100 Td <007000750062006C00690063> Tj ET";
    let type3_text = [TEXT.as_bytes(), b" BT /T3 20 Tf 20 100 Td (a) Tj ET"].concat();
    let cases: [(&str, Vec<u8>, &[u8]); 3] = [
        ("/FirstChar", page_res("/Font << /F1 6 0 R >>", TEXT.as_bytes(), vec![obj(&format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 4294967295 /Widths [0 {wide}] >>"))]), b"CRET"),
        ("/W", page_res("/Font << /F2 6 0 R >>", cid_text, vec![
            obj("<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H /DescendantFonts [7 0 R] /ToUnicode 8 0 R >>"),
            obj(&format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /X /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 1000 /W [4294967295 [{wide}] 4294967200 4294967295 700] >>")),
            stream("", cmap),
        ]), b"\0C\0R\0E\0T"),
        ("/Differences", page_res("/Font << /F1 5 0 R /T3 6 0 R >>", &type3_text, vec![
            obj("<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /sq 7 0 R >> /Encoding << /Type /Encoding /Differences [4294967295 /sq /sq] >> /FirstChar 97 /LastChar 97 /Widths [100] >>"),
            stream("", b"100 0 0 0 1000 1000 d1 0 0 1000 1000 re f"),
        ]), b"CRET"),
    ];
    for (name, bytes, rest) in cases {
        let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
        assert!(!holds(&scan(&out, None), rest), "{name}: part of the text under the area is still in the file");
    }
}

/// An indirect category dictionary shared across categories (`/XObject 10 0 R /Properties 10 0 R`)
/// or aliased with `/Resources` itself (`/Resources 10 0 R`, `/XObject 10 0 R`) must still have
/// dropped secret entries stripped without being skipped or overwritten by a stale snapshot.
fn aliased_and_self_referential_resource_dicts_still_retire_secrets() {
    // Cross-category alias: Properties and XObject point to the same indirect dictionary 6 0 R.
    let cross = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] /Resources << /XObject 6 0 R /Properties 6 0 R /Font << /F1 5 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
            stream("", b"/Span /MC0 BDC BT /F1 20 Tf 20 150 Td (SECRET) Tj 0 -100 Td (public) Tj ET EMC"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /MC0 7 0 R >>"),
            obj("<< /ActualText (SECRET) >>"),
        ],
        "",
    );
    let out = redact_save(&cross, &Ask::new(secret_areas(&cross, None))).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "cross-category aliased dict leaked SECRET");

    // Self-referential /Resources 6 0 R with /XObject 6 0 R and a direct /Font entry also dropped.
    let self_ref = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] /Resources 6 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
            stream("", b"q /Fm0 Do Q BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /XObject 6 0 R /Fm0 7 0 R /Font << /F1 5 0 R /F2 8 0 R >> >>"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        "",
    );
    let out = redact_save(&self_ref, &Ask::new(vec![(0, vec![[0.0, 20.0, 200.0, 60.0]])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "self-referential /Resources leaked SECRET");
}

/// Another page writing `/Fm0` inside a literal string, comment, inline image payload, inline
/// dictionary, or a different resource category (`/F1` font vs `/F1` dropped XObject) must not
/// keep a redacted Form XObject reachable in a shared `/Resources` dictionary.
fn decoy_names_in_strings_comments_and_other_categories_dont_leak() {
    let cases: [(&str, &str, &str); 5] = [
        ("literal-string", "/Fm0", "BT /F1 14 Tf 20 100 Td (See https://example.com/Fm0) Tj ET"),
        ("escaped-in-string", "/Fm#200", "BT /F1 14 Tf 20 100 Td (path /Fm#200) Tj ET"),
        ("comment", "/Fm0", "% /Fm0 Do\nBT /F1 14 Tf 20 100 Td (public) Tj ET"),
        ("inline-image", "/Fm0", "BI /W 1 /H 1 /CS /G /BPC 8 ID /Fm0 EI BT /F1 14 Tf 20 100 Td (public) Tj ET"),
        ("cross-category", "/F1", "/F1 << /F1 1 >> BDC BT /F1 14 Tf 20 100 Td (public) Tj ET EMC"),
    ];
    for (label, res_name, page2) in cases {
        let bytes = build(
            &[
                obj("<< /Type /Catalog /Pages 2 0 R >>"),
                obj(&format!(
                    "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << {res_name} 7 0 R >> /Font << /F1 8 0 R >> >> >>"
                )),
                obj("<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>"),
                obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>"),
                stream("", format!("q {res_name} Do Q").as_bytes()),
                stream("", page2.as_bytes()),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
                obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            ],
            "",
        );
        let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
        assert_eq!(leaks(&out, None), Vec::<String>::new(), "{label}: decoy kept redacted XObject alive");
    }
}

/// Escaped resource names (`/Fm#201`, `/Fm#231`, `/Fm#2f1`) retire cleanly when unused, and
/// retirement covers secondary sources' page trees and duplicated pages created by `SetPages`.
fn escaped_and_multi_source_shared_resources_retire_without_leaks() {
    for name in ["/Fm#201", "/Fm#231", "/Fm#2f1"] {
        let bytes = build(
            &[
                obj("<< /Type /Catalog /Pages 2 0 R >>"),
                obj(&format!(
                    "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << {name} 7 0 R >> /Font << /F1 8 0 R >> >> >>"
                )),
                obj("<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>"),
                obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>"),
                stream("", format!("q {name} Do Q").as_bytes()),
                stream("", b"BT /F1 14 Tf 20 100 Td (public) Tj ET"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
                obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            ],
            "",
        );
        let out = redact_save(&bytes, &Ask::new(secret_areas(&bytes, None))).unwrap();
        assert_eq!(leaks(&out, None), Vec::<String>::new(), "{name}: escaped XObject leaked");
    }

    // Secondary source with shared /Pages /Resources: redacting page 0 of src1 must retire /Fm0
    // from src1's /Pages tree so src1 page 1 doesn't carry it into the saved file.
    let src0 = page_doc("", "", "", b"BT /F1 14 Tf 20 100 Td (cover) Tj ET", vec![], "");
    let src1 = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << /Fm0 7 0 R >> /Font << /F1 8 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>"),
            stream("", b"q /Fm0 Do Q"),
            stream("", b"BT /F1 14 Tf 20 100 Td (other) Tj ET"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(src0)), None, None).unwrap();
    let s1 = d.add_source(Arc::new(Source::open(Arc::new(Bytes::Owned(src1.clone())), None, 1).unwrap()));
    d.apply(Op::SetPages {
        picks: vec![
            edit::Pick { source: 0, page: 0, rotate: 0 },
            edit::Pick { source: s1, page: 0, rotate: 0 },
            edit::Pick { source: s1, page: 1, rotate: 0 },
        ],
        options: Default::default(),
    })
    .unwrap();
    let rects = secret_areas(&src1, None)[0].1.clone();
    d.apply(Op::Redact { areas: vec![(1, rects)], images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: true }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "secondary source shared /Resources leaked SECRET");

    // Duplicated page (SetPages creates an unlinked Ref::NEW copy with its own direct /Resources).
    let dup = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /XObject << /Fm0 7 0 R >> /Font << /F1 8 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /XObject << /Fm0 7 0 R >> /Font << /F1 8 0 R >> >> >>"),
            stream("", b"q /Fm0 Do Q"),
            stream("", b"BT /F1 14 Tf 20 100 Td (other) Tj ET"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        "",
    );
    let rects = secret_areas(&dup, None)[0].1.clone();
    let mut d = edit::open(Arc::new(Bytes::Owned(dup)), None, None).unwrap();
    d.apply(Op::SetPages {
        picks: vec![
            edit::Pick { source: 0, page: 0, rotate: 0 },
            edit::Pick { source: 0, page: 1, rotate: 0 },
            edit::Pick { source: 0, page: 1, rotate: 0 },
        ],
        options: Default::default(),
    })
    .unwrap();
    d.apply(Op::Redact { areas: vec![(0, rects)], images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: true }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "duplicated page copy leaked SECRET");
}

/// An inherited /Pages /Resources tiling pattern replaced by redact_cell under the same name
/// must retire the original unredacted pattern stream instead of leaking it.
fn an_inherited_pages_tiling_pattern_replaced_under_same_name_retires_old_cell() {
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> /Pattern << /P1 6 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>"),
            stream("", b"/Pattern cs /P1 scn 0 120 200 60 re f /Pattern cs /P1 scn 0 0 20 20 re f BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            stream(
                "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 200 200] /XStep 200 /YStep 200 /Resources << /Font << /F1 5 0 R >> >>",
                b"0 g BT /F1 20 Tf 20 150 Td (SECRET) Tj ET 150 130 30 30 re f",
            ),
        ],
        "",
    );
    let out = redact_save(&bytes, &Ask::new(vec![(0, vec![OVER_SECRET])])).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "inherited tiling pattern under the same name leaked SECRET");
}

/// Cyclic direct Type3 and ExtGState /Resources graphs terminate cleanly in images_under/redact.
fn cyclic_direct_type3_and_extgstate_resources_terminate() {
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources 6 0 R >>"),
            stream("", b"/T3 20 Tf 20 150 Td (a) Tj /GS1 gs 0 g 0 0 100 100 re f BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Font << /F1 5 0 R /T3 << /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 7 0 R >> /Encoding << /Type /Encoding /Differences [97 /a] >> /FirstChar 97 /LastChar 97 /Widths [1000] /Resources 6 0 R >> >> /ExtGState << /GS1 << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 8 0 R >> >> >> >>"),
            stream("", b"100 0 0 0 1000 1000 d1 0 0 1000 1000 re f"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources 6 0 R", b"0 g 0 0 200 200 re f"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![OVER_SECRET])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "cyclic resources leaked SECRET");
}

/// Redacting all 100 pages sharing one /Pages /Resources dictionary stays linear and clean.
fn hundred_page_shared_resources_redaction_is_fast() {
    let mut objs = Vec::new();
    objs.push(obj("<< /Type /Catalog /Pages 2 0 R >>"));
    let kids: Vec<String> = (0..100).map(|p| format!("{} 0 R", p + 3)).collect();
    objs.push(obj(&format!(
        "<< /Type /Pages /Kids [{}] /Count 100 /MediaBox [0 0 200 200] /Resources << /Font << /F1 103 0 R >> /XObject << /Fm0 104 0 R >> >> >>",
        kids.join(" ")
    )));
    for _ in 0..100 {
        objs.push(obj("<< /Type /Page /Parent 2 0 R /Contents 105 0 R >>"));
    }
    objs.push(obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"));
    objs.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 103 0 R >> >>", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj 0 -100 Td (public) Tj ET"));
    objs.push(stream("", b"q /Fm0 Do Q"));
    let bytes = build(&objs, "");
    let areas: Vec<(usize, Vec<[f64; 4]>)> = (0..100).map(|i| (i, vec![OVER_SECRET])).collect();
    let started = std::time::Instant::now();
    let out = redact_save(&bytes, &Ask::new(areas)).unwrap();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    eprintln!("100-page shared-resource redaction: {ms:.1} ms");
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "100-page shared resource leaked SECRET");
    assert!(ms < 30_000.0, "100-page shared-resource redaction took {ms:.1} ms");
}

/// Redacting an annotation removes its indirect/inline popup and `/IRT` reply family (including
/// unlisted intermediates and hit inline popups) without deleting unrelated popup-backed comment
/// threads or corrupting live pages/fonts referenced by malformed `/Popup` or `/Parent` entries.
fn annotation_closure_preserves_unrelated_threads_and_closes_replies() {
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 16 0 R 18 0 R << /Type /Annot /Subtype /Text /Rect [110 10 120 20] /IRT 6 0 R /Contents (SECRET_INLINE_REPLY) >> << /Type /Annot /Subtype /Popup /Rect [20 140 80 180] /Parent 16 0 R >>] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6 & 7: hit note + listed popup.
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_NOTE) /Popup 7 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [100 10 150 30] /Parent 6 0 R /Contents (SECRET_POPUP) >>"),
            // 8 & 9: unlisted /IRT intermediate + listed leaf reply.
            obj("<< /Type /Annot /Subtype /Text /Rect [100 10 120 30] /IRT 6 0 R /Contents (SECRET_MID) >>"),
            obj("<< /Type /Annot /Subtype /Text /Rect [120 10 140 30] /IRT 8 0 R /Contents (SECRET_LEAF) >>"),
            // 10, 11 & 12: completely unrelated normal comment thread (note + listed popup + /IRT reply) — MUST SURVIVE!
            obj("<< /Type /Annot /Subtype /Text /Rect [160 10 180 30] /Contents (KEEP_NOTE) /Popup 11 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [160 40 190 60] /Parent 10 0 R /Contents (KEEP_POPUP) >>"),
            obj("<< /Type /Annot /Subtype /Text /Rect [160 70 180 90] /IRT 10 0 R /Contents (KEEP_REPLY) >>"),
            // 13, 14 & 15: surviving note + malformed popups pointing /Parent at Page 3 and Font 5.
            obj("<< /Type /Annot /Subtype /Text /Rect [130 10 145 25] /Contents (KEEP_OTHER) /Popup 14 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [130 30 145 45] /Parent 3 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [20 140 80 180] /Parent 5 0 R >>"),
            // 16: parent note removed via hit inline /Popup.
            obj("<< /Type /Annot /Subtype /Text /Rect [10 50 30 70] /Contents (SECRET_FROM_INLINE_POP) >>"),
            // 17 & 18: unlisted /IRT reply reachable only through listed popup 18.
            obj("<< /Type /Annot /Subtype /Text /Rect [95 10 105 20] /IRT 6 0 R /Popup 18 0 R /Contents (SECRET_UNLISTED_VIA_POP) >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [95 25 105 35] /Parent 17 0 R /Contents (SECRET_POP_OF_UNLISTED) >>"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    let hay = scan(&out, None);
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "annotation closure leaked SECRET");
    for keep in [b"KEEP_NOTE".as_slice(), b"KEEP_POPUP", b"KEEP_REPLY", b"KEEP_OTHER", b"Helvetica"] {
        assert!(holds(&hay, keep), "unrelated live thread dropped: {}", String::from_utf8_lossy(keep));
    }
    let src = Source::open(Arc::new(Bytes::Owned(out)), None, 0).unwrap();
    let p0 = src.page_refs()[0];
    let annots = src.get_dict(p0.num, p0.gn).unwrap().get(b"Annots").and_then(|o| o.as_array()).cloned().unwrap();
    assert_eq!(annots.len(), 5, "expected 5 surviving annotations (10, 11, 12, 13, 14): {annots:?}");
}

/// Redacting two areas across duplicate `/Kids` entries targeting the same page object merges both
/// areas into one rewrite so the second pass cannot overwrite the first pass's text or image cut.
fn duplicate_kids_redacts_all_areas_without_overwriting() {
    let red_img = [255u8, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0];
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R 3 0 R] /Count 2 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>"),
            stream("", b"q 60 0 0 160 20 20 cm /Im1 Do Q BT /F1 20 Tf 100 150 Td (SECRET_TOP) Tj 0 -100 Td (SECRET_BOT) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8", &red_img),
        ],
        "",
    );
    let ask = Ask {
        terms: vec![],
        remove_hidden: false,
        ..Ask::new(vec![(0, vec![[0.0, 15.0, 200.0, 65.0]]), (1, vec![[0.0, 135.0, 200.0, 185.0]])])
    };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "duplicate /Kids overwrote earlier text area");
    let top_px = pixel(&out, None, 50, 40);
    let bot_px = pixel(&out, None, 50, 160);
    assert!(top_px != [255, 0, 0] && bot_px != [255, 0, 0], "duplicate /Kids overwrote image redaction: top={top_px:?} bot={bot_px:?}");
}

/// Direct `edit::redact::redact` calls roll back atomically on error, forbid incremental saves, and
/// participate in undo/redo just like `Op::Redact`.
fn direct_redact_is_transactional_and_records_rewrite_state() {
    let two_page_bad = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Annots [8 0 R] >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 7 0 R >>"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            stream("", b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
            stream("/Filter /DCTDecode", b"not-a-jpeg"),
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (NOTE_KEEP) >>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(two_page_bad)), None, None).unwrap();
    assert!(redact::redact(&mut d, &[(0, vec![[10.0, 15.0, 90.0, 70.0]]), (1, vec![[10.0, 15.0, 90.0, 70.0]])], &[], None, &[], false).is_err());
    let after_err = d.to_bytes(&SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert!(holds(&scan(&after_err, None), b"NOTE_KEEP"), "failed direct redact left page 1 mutated");

    let simple = page_doc("", "", "", TEXT.as_bytes(), vec![], "");
    let mut d = edit::open(Arc::new(Bytes::Owned(simple)), None, None).unwrap();
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    redact::redact(&mut d, &[(0, vec![[0.0, 0.0, 200.0, 200.0]])], &[], None, &["SECRET".into()], false).unwrap();
    assert!(d.to_bytes(&SaveOptions { mode: edit::SaveMode::Incremental, ..Default::default() }).is_err(), "direct redact must forbid incremental save");
    d.undo().unwrap();
    assert_eq!(d.get_dict(d.page(0).unwrap()).unwrap().get(b"Rotate").and_then(|v| v.as_f64()), Some(90.0), "undoing direct redact lost prior rotation");
    let after_undo = d.to_bytes(&SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert!(holds(&scan(&after_undo, None), b"SECRET"), "undoing direct redact did not restore SECRET");
    d.redo().unwrap();
    let after_redo = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&after_redo, None), Vec::<String>::new(), "redoing direct redact did not remove SECRET");
}

/// Covers minimal hit annotations (without `/Type`/`/Subtype`), indirect `/Subtype` media clips
/// with `/IRT`-linked `/Widget` fields under `remove_hidden`, and chained overlay `/Annots` refs.
fn annotation_closure_handles_minimal_seeds_indirect_media_and_chained_annots() {
    // 1. Subtype-less annotation listed on two pages with a /Popup and /IRT reply.
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >> >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Annots [7 0 R 8 0 R 9 0 R] >>"),
            obj("<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Annots [7 0 R] >>"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Rect [20 140 80 180] /Contents (SECRET_MINIMAL) /Popup 8 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [120 10 160 30] /Parent 7 0 R /Contents (SECRET_POPUP) >>"),
            obj("<< /Type /Annot /Subtype /Text /Rect [120 40 160 60] /IRT 7 0 R /Contents (SECRET_REPLY) >>"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "minimal seed annotation or family leaked");

    // 2. Indirect /Subtype media clip removed via remove_hidden scrubs /IRT-linked /Widget in AcroForm.
    let media_bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [8 0 R] >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 8 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Type /Annot /Subtype 7 0 R /Rect [10 10 20 20] /A << /S /Rendition /R << /S /MR /C << /D << /Type /Filespec /F (SECRET_CLIP.mp4) >> >> >> >> >>"),
            obj("/Screen"),
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (code) /V (SECRET_FIELD) /Rect [100 100 150 120] /IRT 6 0 R >>"),
        ],
        "",
    );
    let media_ask = Ask { terms: vec!["SECRET_CLIP".into()], remove_hidden: true, ..Ask::new(vec![]) };
    let media_out = redact_save(&media_bytes, &media_ask).unwrap();
    assert_eq!(leaks(&media_out, None), Vec::<String>::new(), "indirect /Subtype media or /IRT widget leaked");

    // 3. Chained overlay Obj::Ref for /Annots holder still removes hit annotation.
    let chain_bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots 6 0 R >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("[8 0 R]"),
            obj("[8 0 R]"),
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_CHAIN) >>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(chain_bytes)), None, None).unwrap();
    d.set(reader_ops::pdf::Ref { src: 0, num: 6, gn: 0 }, Obj::Ref(reader_ops::pdf::Ref { src: 0, num: 7, gn: 0 }));
    redact::redact(&mut d, &[(0, vec![[10.0, 15.0, 90.0, 70.0]])], &[], None, &[], false).unwrap();
    let chain_out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&chain_out, None), Vec::<String>::new(), "chained overlay /Annots holder leaked");
}

/// Multi-source/`ReplacePages` and sourceless blank docs scrub `/AcroForm` and `/XFA`, choice
/// fields clear `/I` (including inherited `/Opt` and stream `/RV`), `/CO` prunes removed widgets,
/// and indirect `/Subtype`, mixed inline/indirect `/Kids`, inline widgets, and `/Parent`-only
/// widgets + siblings clear values and appearances without corrupting non-field targets.
fn form_scrub_handles_multisource_choice_i_co_and_parent_only_widgets() {
    // 1. Multi-source ReplacePages & SetPages: incoming source's /AcroForm values and /XFA must be scrubbed.
    let base_pdf = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (base) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ],
        "",
    );
    let rev_pdf = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] /XFA 7 0 R /NeedsRendering true >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (rev) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (ssn) /V (SECRET_REV_VAL) /Rect [100 100 160 120] >>"),
            stream("", b"<xfa>SECRET_REV_XFA</xfa>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(base_pdf.clone())), None, None).unwrap();
    let s1 = d.add_source(Arc::new(Source::open(Arc::new(Bytes::Owned(rev_pdf.clone())), None, 1).unwrap()));
    d.apply(Op::ReplacePages { source: s1, mappings: vec![(0, 0)], append_unmatched: false, id: "rp".into(), date: "D:20260101000000Z".into() }).unwrap();
    let rep = redact::redact(&mut d, &[], &[], None, &["SECRET_REV_VAL".into()], false).unwrap();
    assert!(rep.xfa_removed && rep.fields_cleared >= 1, "ReplacePages form/XFA not scrubbed: {rep:?}");
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "ReplacePages form or XFA leaked");

    // SetPages with both sources active.
    let mut d = edit::open(Arc::new(Bytes::Owned(base_pdf)), None, None).unwrap();
    let s1 = d.add_source(Arc::new(Source::open(Arc::new(Bytes::Owned(rev_pdf)), None, 1).unwrap()));
    d.set_pages(vec![edit::Pick { source: 0, page: 0, rotate: 0 }, edit::Pick { source: s1, page: 0, rotate: 0 }], edit::AssembleOptions::default()).unwrap();
    redact::redact(&mut d, &[], &[], None, &["SECRET_REV_VAL".into()], false).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "SetPages secondary form or XFA leaked");

    // 2. Sourceless blank document with /AcroForm + /XFA still scrubs form values and XFA.
    let mut blank = edit::new_blank(1, [200.0, 200.0]).unwrap();
    let w_ref = blank.add(Obj::Dict({
        let mut wd = reader_ops::pdf::Dict::new();
        wd.set("Type", Obj::name(b"Annot"));
        wd.set("Subtype", Obj::name(b"Widget"));
        wd.set("FT", Obj::name(b"Tx"));
        wd.set("T", Obj::Str(b"blank_field".to_vec()));
        wd.set("V", Obj::Str(b"SECRET_BLANK".to_vec()));
        wd.set("Rect", Obj::Array(vec![Obj::Int(20), Obj::Int(140), Obj::Int(80), Obj::Int(180)]));
        wd
    }));
    let xfa_ref = blank.add(Obj::Stream(Box::new(reader_ops::pdf::StreamObj { dict: reader_ops::pdf::Dict::new(), data: reader_ops::pdf::Data::Bytes(Arc::from(b"<xfa>SECRET_BLANK_XFA</xfa>".as_slice())) })));
    let mut af = reader_ops::pdf::Dict::new();
    af.set("Fields", Obj::Array(vec![Obj::Ref(w_ref)]));
    af.set("XFA", Obj::Ref(xfa_ref));
    let root = blank.root().unwrap();
    let mut cat = blank.get_dict(root).unwrap();
    cat.set("AcroForm", Obj::Dict(af));
    blank.set(root, Obj::Dict(cat));
    let rep = redact::redact(&mut blank, &[], &[], None, &["SECRET_BLANK".into()], false).unwrap();
    assert!(rep.xfa_removed && rep.fields_cleared >= 1, "sourceless blank doc form/XFA skipped: {rep:?}");
    let out = blank.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "sourceless blank doc leaked");

    // 3. Choice /I, stream /RV, /CO pruning, indirect /Subtype, mixed inline/indirect /Kids,
    //    inline unnamed widget, /Parent-only widget + sibling /AP, and non-field /Parent protection.
    let form_pdf = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [8 0 R 9 0 R 10 0 R 11 0 R 13 0 R 15 0 R 16 0 R 18 0 R 19 0 R 21 0 R 23 0 R << /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 24 0 R >>] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: AcroForm with /CO referencing hit widget 10 and surviving field 11.
            obj("<< /Fields [7 0 R 10 0 R 11 0 R 12 0 R 14 0 R 17 0 R 24 0 R] /CO [10 0 R 11 0 R] >>"),
            // 7: Choice field with /V (Yes) /I [1] whose widget 8 is redacted (widget 9 survives -> /I must go).
            obj("<< /FT /Ch /T (consent) /Opt [(No) (Yes)] /V (Yes) /I [1] /Kids [8 0 R 9 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 7 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [100 10 140 30] /Parent 7 0 R >>"),
            // 10: Hit named widget listed in /CO — must leave /CO so SECRET_CO isn't kept reachable.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (calc) /V (SECRET_CO) /Rect [20 140 80 180] >>"),
            // 11: Choice field with /I [1] only (no /V) + indirect /Subtype /Widget (obj 25) + /AP -> /I and /AP must go.
            obj("<< /Type /Annot /Subtype 25 0 R /FT /Ch /T (tier) /Opt [[(0) (Public)] [(1) (SECRET_OPT)]] /I [1] /Rect [100 40 140 60] /AP << /N 30 0 R >> >>"),
            // 12 & 13: Field with stream /RV holding SECRET_RV + indirect /Subtype /Widget (obj 25).
            obj("<< /FT /Tx /T (rich) /RV 26 0 R /Kids [13 0 R] >>"),
            obj("<< /Type /Annot /Subtype 25 0 R /Rect [100 70 140 90] /Parent 12 0 R /AP << /N 27 0 R >> >>"),
            // 14, 15, 16: Mixed inline + indirect /Kids under cleared parent 14 -> indirect widget 16 loses /AP.
            obj("<< /FT /Tx /T (mixed) /V (SECRET_MIXED) /Kids [<< /Kids [16 0 R] >> 15 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [100 100 140 120] /Parent 14 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [145 100 185 120] /Parent 14 0 R /AP << /N 28 0 R >> >>"),
            // 17, 18, 19: Listed parent 17 with /Parent-only hit widget 18 and /Parent-only surviving sibling 19 (not in /Kids).
            obj("<< /FT /Tx /T (par_only) /V (SECRET_PAR_ONLY) >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 17 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [145 40 185 60] /Parent 17 0 R /AP << /N 29 0 R >> >>"),
            // 20 & 21: Unlisted parent 20 (not in /Fields) with hit unnamed widget 21.
            obj("<< /FT /Tx /T (unlisted_par) /V (SECRET_UNLISTED_PAR) >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 20 0 R >>"),
            // 22 & 23: Malformed widget 23 with /Parent pointing at Page 3 (must not corrupt Page 3).
            obj("<< /FT /Tx /T (keep_ok) /V (KEEP_PUBLIC) >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 3 0 R >>"),
            // 24: Parent cleared via hit inline unnamed widget in /Annots.
            obj("<< /FT /Tx /T (inline_hit_par) /V (SECRET_INLINE_HIT_PAR) >>"),
            // 25: Indirect /Widget subtype name.
            obj("/Widget"),
            // 26..29: Stream /RV and /AP streams holding secrets.
            stream("", b"SECRET_RV"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", b"BT /F1 10 Tf (SECRET_AP_RV) Tj ET"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", b"BT /F1 10 Tf (SECRET_AP_MIX) Tj ET"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", b"BT /F1 10 Tf (SECRET_AP_SIB) Tj ET"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", b"BT /F1 10 Tf (SECRET_AP_TIER) Tj ET"),
        ],
        "",
    );
    let ask = Ask {
        terms: vec!["SECRET_OPT".into(), "SECRET_RV".into(), "SECRET_MIXED".into()],
        remove_hidden: false,
        ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])])
    };
    let out = redact_save(&form_pdf, &ask).unwrap();
    let src = Source::open(Arc::new(Bytes::Owned(out.clone())), None, 0).unwrap();
    let af = src.get_dict(src.root().num, src.root().gn).unwrap().get(b"AcroForm").cloned().unwrap();
    let af_dict = match af { Obj::Ref(r) => src.get_dict(r.num, r.gn).unwrap(), Obj::Dict(d) => d, _ => panic!() };
    let co = af_dict.get(b"CO").and_then(|o| o.as_array()).cloned().unwrap_or_default();
    assert_eq!(co.len(), 1, "hit widget 10 was not pruned from /CO: {co:?}");
    let fields = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(out.clone())), None).unwrap().form().fields;
    for f in &fields {
        if f.name == "consent" || f.name == "tier" {
            assert!(f.selected.is_empty(), "choice field {} retained /I selection: {:?}", f.name, f.selected);
        }
    }
    let hay = scan(&out, None);
    for secret in [
        b"SECRET_CO".as_slice(), b"SECRET_RV", b"SECRET_MIXED", b"SECRET_PAR_ONLY",
        b"SECRET_UNLISTED_PAR", b"SECRET_INLINE_HIT_PAR", b"SECRET_AP_RV", b"SECRET_AP_MIX", b"SECRET_AP_SIB", b"SECRET_AP_TIER",
    ] {
        assert!(!holds(&hay, secret), "form scrub leaked {}", String::from_utf8_lossy(secret));
    }
    assert!(holds(&hay, b"public"), "malformed /Parent -> Page corrupted page content");
}

/// Action sweeping covers all owners (annotations, `/PresSteps` `/NavNode`, outlines, form fields,
/// `/AcroForm /AA`, `/Names /JavaScript`, and multi-source catalogs), follows chains past depth 8
/// and cycles without stack overflow, matches source-qualified `Ref`s, and preserves surviving
/// `/Fields`, `/Hide /T`, `/Movie /T`, and live `/Next` actions.
fn action_sweep_covers_all_owners_and_preserves_live_targets() {
    let bytes = build(
        &[
            // 1: Catalog with /Outlines, /AcroForm (with own /AA + fields), and /Names /JavaScript.
            obj("<< /Type /Catalog /Pages 2 0 R /Outlines 18 0 R /AcroForm << /AA << /WC << /S /Hide /T 6 0 R >> >> /Fields [7 0 R 20 0 R] >> /Names << /JavaScript << /Names [(init) << /S /JavaScript /JS (ok) /Next << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_JS_NEXT) >> >> >> >>] >> >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            // 3: Page with /PresSteps (/Type /NavNode) + indirect and inline annotations.
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /PresSteps 16 0 R /Annots [6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 20 0 R << /Type /Annot /Subtype /Link /Rect [150 10 170 20] /A << /S /Hide /T 6 0 R /Next << /S /URI /URI (https://keep-inline.example) >> >> >>] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: Hit note (removed).
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_NOTE) >>"),
            // 7: Hit named widget (removed) — dead name `secret_field`.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (secret_field) /V (SECRET_VAL) /Rect [20 140 80 180] >>"),
            // 8: Hit Movie with title (shared_movie) AND 9: surviving Movie with SAME title (shared_movie).
            obj("<< /Type /Annot /Subtype /Movie /T (shared_movie) /Rect [20 140 80 180] >>"),
            obj("<< /Type /Annot /Subtype /Movie /T (shared_movie) /Rect [150 150 180 180] >>"),
            // 10: Hit Movie with unique title (SECRET_MOVIE).
            obj("<< /Type /Annot /Subtype /Movie /T (SECRET_MOVIE) /Rect [20 140 80 180] >>"),
            // 11: Surviving link with /SubmitForm naming both removed (7) and surviving (20) fields -> keep URL & field 20!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 10 120 30] /A << /S /SubmitForm /F (https://submit.example) /Fields [7 0 R 20 0 R] >> >>"),
            // 12: Surviving link with /ResetForm naming ONLY removed field (7, Obj::Name /secret_field) + live /Next URI -> promote URI!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 40 120 60] /A << /S /ResetForm /Fields [/secret_field] /Next << /S /URI /URI (https://keep-next.example) >> >> >>"),
            // 13: Surviving link playing (shared_movie) -> MUST SURVIVE because movie 9 still has that title!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 70 120 90] /A << /S /Movie /T (shared_movie) /Operation /Play >> >>"),
            // 14: Surviving link playing unique dead movie (SECRET_MOVIE) -> MUST BE DROPPED!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 100 120 120] /A << /S /Movie /T (SECRET_MOVIE) /Operation /Play >> >>"),
            // 15: Surviving link pointing into depth-10 /Next chain (objs 21..30) whose tail hits 6 0 R -> tail pruned, head URI kept!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 130 120 150] /A 21 0 R >>"),
            // 16 & 17: Typed /Type /NavNode /PresSteps chain: 16 has live /NA and dead /PA; 17 has dead /PA.
            obj("<< /Type /NavNode /NA << /S /URI /URI (https://keep-nav.example) >> /PA << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_NAV1) >> >> >> /Next 17 0 R >>"),
            obj("<< /Type /NavNode /PA << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_NAV2) >> >> >> >>"),
            // 18 & 19: Outline pointing at dead /Hide /T 6 0 R.
            obj("<< /Type /Outlines /First 19 0 R /Last 19 0 R /Count 1 >>"),
            obj("<< /Title (Chapter 1) /Parent 18 0 R /A << /S /Hide /T 6 0 R /Next << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_OUTLINE) >> >> >> >> >>"),
            // 20: Surviving widget with /AA pointing at removed 6 0 R.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (keep_field) /V (KEEP_VAL) /Rect [150 40 180 60] /AA << /K << /S /Hide /T 6 0 R >> >> >>"),
            // 21..30: 10-deep /Next chain (past old depth-8 cap), with cyclic back-edge 29 -> 21 and dead leaf 30.
            obj("<< /S /URI /URI (https://keep-deep.example) /Next 22 0 R >>"),
            obj("<< /S /URI /URI (https://hop2.example) /Next 23 0 R >>"),
            obj("<< /S /URI /URI (https://hop3.example) /Next 24 0 R >>"),
            obj("<< /S /URI /URI (https://hop4.example) /Next 25 0 R >>"),
            obj("<< /S /URI /URI (https://hop5.example) /Next 26 0 R >>"),
            obj("<< /S /URI /URI (https://hop6.example) /Next 27 0 R >>"),
            obj("<< /S /URI /URI (https://hop7.example) /Next 28 0 R >>"),
            obj("<< /S /URI /URI (https://hop8.example) /Next 29 0 R >>"),
            obj("<< /S /URI /URI (https://hop9.example) /Next [21 0 R 30 0 R] >>"),
            obj("<< /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_DEEP) >> >> >>"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "action sweep leaked SECRET");
    let hay = scan(&out, None);
    for keep in [
        b"https://submit.example".as_slice(),
        b"https://keep-next.example",
        b"https://keep-inline.example",
        b"https://keep-nav.example",
        b"https://keep-deep.example",
        b"shared_movie",
        b"KEEP_VAL",
    ] {
        assert!(holds(&hay, keep), "action sweep dropped live action/target: {}", String::from_utf8_lossy(keep));
    }

    // Multi-source Ref qualification: removing obj 6 in source 1 must NOT drop source 0's link to source 0's obj 6.
    let src0 = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (src0) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Type /Annot /Subtype /Screen /Rect [140 10 180 40] /Contents (KEEP_SRC0_SCREEN) >>"),
            obj("<< /Type /Annot /Subtype /Link /Rect [100 10 130 40] /A << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (KEEP_SRC0_ACTION) >> >> >> >>"),
        ],
        "",
    );
    let src1 = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (src1) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_SRC1_OBJ6) >>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(src0)), None, None).unwrap();
    let s1 = d.add_source(Arc::new(Source::open(Arc::new(Bytes::Owned(src1)), None, 1).unwrap()));
    d.set_pages(vec![edit::Pick { source: 0, page: 0, rotate: 0 }, edit::Pick { source: s1, page: 0, rotate: 0 }], edit::AssembleOptions::default()).unwrap();
    redact::redact(&mut d, &[(1, vec![[10.0, 15.0, 90.0, 70.0]])], &[], None, &[], false).unwrap();
    let multi_out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(leaks(&multi_out, None), Vec::<String>::new(), "source 1 obj 6 leaked");
    assert!(holds(&scan(&multi_out, None), b"KEEP_SRC0_ACTION"), "source 1 obj 6 collided with source 0 obj 6 action");
}


/// Hardening cases from combined form/action audit: cyclic indirect `/Next` & `/Kids` arrays
/// terminate cleanly, untyped streams pointed to by malformed `/Parent` survive intact, multi-level
/// unnamed `/Parent` chains clear `/V` and sibling `/AP`, `remove_hidden` removes hidden media
/// before blotting `/T`, surviving non-widget `/T` does not suppress `dead_names`, surviving
/// unnamed widgets keep field names alive on `SetPages` docs, promoted indirect `/Next` arrays stay
/// valid action dicts, and inline `/PresSteps` sweeps linked `/Next` nav nodes.
fn audit_hardening_form_and_action_edge_cases() {
    // 1. Cyclic indirect /Next array + cyclic indirect /Kids array + untyped stream /Parent +
    //    multi-level unnamed /Parent chain + inline /PresSteps -> /Next + promoted indirect /Next array.
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /PresSteps << /Type /NavNode /NA << /S /URI /URI (https://keep-inline-pres.example) >> /Next 16 0 R >> /Annots [7 0 R 9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 15 0 R 17 0 R 19 0 R] >>"),
            // 4: Untyped /Contents stream (no /Type or /Subtype) — malformed widget 12 points /Parent 4 0 R.
            stream("", b"BT /F1 20 Tf 20 50 Td (PUBLIC_STREAM_OK) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: AcroForm with cyclic indirect /Kids array (obj 21) and multi-level unnamed chain 8 -> 14 -> [9, 10].
            obj("<< /Fields [8 0 R << /FT /Tx /T (cyc) /Kids 21 0 R >>] >>"),
            // 7: Hit note (removed).
            obj("<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_NOTE) >>"),
            // 8: Grandparent named field with /V (SECRET_MULTI_PAR) -> unnamed intermediate 14 -> widgets 9 (hit) & 10 (surviving).
            obj("<< /FT /Tx /T (multi_par) /V (SECRET_MULTI_PAR) /Kids [14 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 14 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [140 140 180 180] /Parent 14 0 R /AP << /N 22 0 R >> >>"),
            // 11: Surviving link with dead /Hide + indirect /Next array 20 0 R ([18 0 R 23 0 R]) -> must wrap in valid action dict!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 10 120 30] /A << /S /Hide /T 7 0 R /Next 20 0 R >> >>"),
            // 12: Malformed widget with /Parent pointing at untyped /Contents stream 4 0 R.
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 4 0 R >>"),
            // 13: Surviving link with cyclic indirect /Next array 24 0 R ([24 0 R 24 0 R]).
            obj("<< /Type /Annot /Subtype /Link /Rect [100 40 120 60] /A << /S /URI /URI (https://keep-cyc-next.example) /Next 24 0 R >> >>"),
            // 14: Unnamed intermediate field between 8 and [9, 10].
            obj("<< /Parent 8 0 R /Kids [9 0 R 10 0 R] >>"),
            // 15: Hit widget named (dup_author) + surviving Text note 17 with /T (dup_author) + link 19 hiding (dup_author).
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup_author) /V (SECRET_DUP) /Rect [20 140 80 180] >>"),
            // 16: NavNode reached via inline /PresSteps /Next.
            obj("<< /Type /NavNode /PA << /S /Rendition /AN 7 0 R /R << /S /MR /C << /D (SECRET_INLINE_NAV_NEXT) >> >> >> >>"),
            // 17: Surviving Text note whose /T (author) equals the removed widget's name — must NOT suppress dead_names!
            obj("<< /Type /Annot /Subtype /Text /T (dup_author) /Rect [140 10 180 30] /Contents (keep note) >>"),
            // 18 & 23: Two live URI targets inside indirect /Next array 20 0 R.
            obj("<< /S /URI /URI (https://keep-promoted-1.example) >>"),
            // 19: Surviving link hiding (dup_author) with SECRET payload in same action — must be dropped!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 70 120 90] /A << /S /Hide /T (dup_author) /Next << /S /Rendition /AN 7 0 R /R << /S /MR /C << /D (SECRET_HIDE_AUTHOR) >> >> >> >> >>"),
            // 20: Indirect /Next array with two live actions.
            obj("[18 0 R 23 0 R]"),
            // 21: Self-cyclic indirect /Kids array.
            obj("[<< /Kids 21 0 R >> << /Kids 21 0 R >>]"),
            // 22: Sibling widget 10's /AP stream holding SECRET_SIB_AP.
            stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", b"BT /F1 10 Tf (SECRET_SIB_AP) Tj ET"),
            // 23: Second live URI target.
            obj("<< /S /URI /URI (https://keep-promoted-2.example) >>"),
            // 24: Self-cyclic indirect /Next array [24 0 R 24 0 R].
            obj("[24 0 R 24 0 R]"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "hardening case leaked SECRET");
    let hay = scan(&out, None);
    for keep in [
        b"PUBLIC_STREAM_OK".as_slice(),
        b"https://keep-inline-pres.example",
        b"https://keep-cyc-next.example",
        b"https://keep-promoted-1.example",
        b"https://keep-promoted-2.example",
    ] {
        assert!(holds(&hay, keep), "hardening case dropped live data: {}", String::from_utf8_lossy(keep));
    }
    // Verify promoted indirect /Next array on link 11 was wrapped in an action dict, not set directly as an array.
    let src = Source::open(Arc::new(Bytes::Owned(out)), None, 0).unwrap();
    let mut saw_promoted_dict = false;
    for num in 1..src.trailer.size.max(1) {
        if let Some(Obj::Dict(d)) = src.get(num, 0)
            && d.name(b"Subtype") == Some(b"Link")
            && let Some(a_obj) = d.get(b"A")
        {
            let a_res = match a_obj {
                Obj::Ref(r) => src.get(r.num, r.gn),
                other => Some(other.clone()),
            };
            assert!(matches!(a_res, Some(Obj::Dict(_))), "promoted /A is not a Dict: {a_res:?}");
            if let Some(Obj::Dict(ad)) = a_res
                && ad.name(b"S") == Some(b"Hide")
                && ad.get(b"Next").is_some()
            {
                saw_promoted_dict = true;
            }
        }
    }
    assert!(saw_promoted_dict, "expected promoted indirect /Next array to be wrapped in an action Dict");

    // 2. remove_hidden = true must remove hidden Movie before blotting /T so sweep_actions catches its title.
    let movie_pdf = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            obj("<< /Type /Annot /Subtype /Movie /T (SECRET_MOVIE) /Movie << /F << /Type /Filespec /F (SECRET_MOVIE.mp4) >> >> /Rect [140 140 180 180] >>"),
            obj("<< /Type /Annot /Subtype /Link /Rect [100 10 120 30] /A << /S /Movie /T (SECRET_MOVIE) /Operation /Play >> >>"),
        ],
        "",
    );
    let ask = Ask { terms: vec!["SECRET_MOVIE".into()], remove_hidden: true, ..Ask::new(vec![]) };
    let out = redact_save(&movie_pdf, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "hidden Movie /T blotted before sweep_actions");

    // 3. Surviving unnamed widget on a SetPages doc keeps field name alive (Exclude-mode /SubmitForm retains /Fields).
    let setpages_pdf = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R] >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 8 0 R 9 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (ok) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: Hit widget named (ssn).
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (ssn) /V (SECRET_SSN) /Rect [20 140 80 180] >>"),
            // 7 & 8: Surviving parent named (ssn) with unnamed surviving widget 8.
            obj("<< /FT /Tx /T (ssn) /V (KEEP_SSN) /Kids [8 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [140 140 180 180] /Parent 7 0 R >>"),
            // 9: Exclude-mode SubmitForm excluding (ssn): must keep /Fields [(ssn)] because widget 8 survives!
            obj("<< /Type /Annot /Subtype /Link /Rect [100 10 120 30] /A << /S /SubmitForm /F (https://excl.example) /Flags 1 /Fields [(ssn)] >> >>"),
        ],
        "",
    );
    let mut d = edit::open(Arc::new(Bytes::Owned(setpages_pdf)), None, None).unwrap();
    d.set_pages(vec![edit::Pick { source: 0, page: 0, rotate: 0 }], edit::AssembleOptions::default()).unwrap();
    redact::redact(&mut d, &[(0, vec![[10.0, 15.0, 90.0, 70.0]])], &[], None, &[], false).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let src = Source::open(Arc::new(Bytes::Owned(out)), None, 0).unwrap();
    let mut kept_exclude_fields = false;
    for num in 1..src.trailer.size.max(1) {
        if let Some(Obj::Dict(d)) = src.get(num, 0)
            && d.name(b"Subtype") == Some(b"Link")
            && let Some(Obj::Dict(ad)) = d.get(b"A")
            && ad.name(b"S") == Some(b"SubmitForm")
            && ad.get(b"Fields").and_then(|f| f.as_array()).is_some_and(|a| !a.is_empty())
        {
            kept_exclude_fields = true;
        }
    }
    assert!(kept_exclude_fields, "SetPages surviving unnamed widget failed to keep Exclude /SubmitForm /Fields intact");
}

/// Retained hybrid widget parents strip annotation secrets while preserving surviving children,
/// and inherited `/V` and `/DV` values are isolated independently per key using shared indirect
/// objects (no output bloat, no shadowing of live `/V` when clearing `/DV`, form-only widgets and
/// split child fields preserved, and orphan inherited values from indirect or inline removed
/// widgets cleared).
fn hybrid_parents_and_inherited_field_values_are_isolated() {
    // 1. Retained hybrid widget (obj 6) with:
    //    - surviving named child (obj 7, own /V)
    //    - surviving named child (obj 8, inheriting hybrid's /V (KEEP_INHERITED))
    //    - surviving split named child (obj 9) with unnamed widget kid (obj 22) inheriting /V
    //    Plus surviving hybrid `total /V (KEEP_TOTAL)` (obj 10) with hit named kid `note` (obj 11),
    //    independent /V vs /DV (obj 12 -> 13 -> hit 14 + surviving unnamed widget 15 with own /DV),
    //    form-only surviving widget (obj 18) sharing parent (obj 16) with hit widget (obj 17),
    //    orphan inherited /V (SECRET_ORPHAN) on parent (obj 19) whose only kid (obj 20) is hit,
    //    and orphan inherited /V (SECRET_INLINE_ORPHAN) on parent (obj 23) whose only inline named
    //    widget is hit.
    let bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 10 0 R 12 0 R 16 0 R 19 0 R 23 0 R] /CO [6 0 R] >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 10 0 R 11 0 R 14 0 R 15 0 R 17 0 R 20 0 R 22 0 R << /Type /Annot /Subtype /Widget /T (inleaf) /Rect [20 140 80 180] /Parent 23 0 R >>] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: Hit hybrid widget with annotation secrets + /V (KEEP_INHERITED) + surviving kids 7, 8, 9 + inline named child.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (group) /V (KEEP_INHERITED) /Contents (SECRET_HYBRID_NOTE) /Rect [20 140 80 180] /AP << /N 21 0 R >> /Kids [7 0 R 8 0 R 9 0 R << /Type /Annot /Subtype /Widget /T (inchild) /Rect [150 70 190 90] >>] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (own) /V (KEEP_OWN) /Rect [100 10 140 30] /Parent 6 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (inh) /Rect [150 10 190 30] /Parent 6 0 R >>"),
            // 9: Surviving split named child under retained hybrid 6, owning unnamed widget 22.
            obj("<< /T (split) /Parent 6 0 R /Kids [22 0 R] >>"),
            // 10 & 11: Surviving hybrid `total /V (KEEP_TOTAL)` with redacted named kid `note` (obj 11).
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (total) /V (KEEP_TOTAL) /Rect [100 40 140 60] /Kids [11 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (note) /V (SECRET_NOTE_KID) /Rect [20 140 80 180] /Parent 10 0 R >>"),
            // 12, 13, 14, 15: Independent /V vs /DV (g /V (KEEP_GP) -> p /DV (SECRET_DV) -> hit named c + live unnamed w with own /DV).
            obj("<< /FT /Tx /T (gp) /V (KEEP_GP) /Kids [13 0 R] >>"),
            obj("<< /T (mid) /DV (SECRET_DV) /Parent 12 0 R /Kids [14 0 R 15 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (gone_c) /Rect [20 140 80 180] /Parent 13 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /DV (KEEP_OWN_DV) /Rect [100 70 140 90] /Parent 13 0 R >>"),
            // 16, 17, 18: Form-only surviving widget 18 (not in /Annots, has /P 3 0 R) sharing parent 16 (/V KEEP_FORM_ONLY /DV KEEP_DEF) with hit widget 17.
            obj("<< /FT /Tx /T (fo) /V (KEEP_FORM_ONLY) /DV (KEEP_DEF) /Kids [17 0 R 18 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (hit_fo) /Rect [20 140 80 180] /Parent 16 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (live_fo) /Rect [100 100 140 120] /P 3 0 R /Parent 16 0 R >>"),
            // 19 & 20: Orphan parent with /V (SECRET_ORPHAN) whose only widget 20 (with own /DV) is hit.
            obj("<< /FT /Tx /T (orph) /V (SECRET_ORPHAN) /Kids [20 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (leaf) /DV (own_dv) /Rect [20 140 80 180] /Parent 19 0 R >>"),
            // 21: Hybrid widget's /AP stream holding SECRET_HYBRID_AP.
            stream("/Type /XObject /Subtype /Form /BBox [0 0 60 40]", b"BT /F1 10 Tf (SECRET_HYBRID_AP) Tj ET"),
            // 22: Surviving unnamed widget kid of split field 9.
            obj("<< /Type /Annot /Subtype /Widget /Rect [150 40 190 60] /Parent 9 0 R >>"),
            // 23: Orphan parent with /V (SECRET_INLINE_ORPHAN) whose only hit child is an inline named widget.
            obj("<< /FT /Tx /T (inorph) /V (SECRET_INLINE_ORPHAN) >>"),
        ],
        "",
    );
    let ask = Ask { terms: vec![], remove_hidden: false, ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]) };
    let out = redact_save(&bytes, &ask).unwrap();
    assert_eq!(leaks(&out, None), Vec::<String>::new(), "hybrid or inherited field leaked SECRET");
    let reopened = edit::open(Arc::new(Bytes::Owned(out.clone())), None, None).unwrap();
    let fields = edit::forms::fields(&reopened);
    let by_name: std::collections::HashMap<_, _> = fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(by_name["group.own"].value, edit::forms::Value::Text("KEEP_OWN".into()));
    assert_eq!(by_name["group.inh"].value, edit::forms::Value::Text("KEEP_INHERITED".into()));
    assert_eq!(by_name["group.split"].value, edit::forms::Value::Text("KEEP_INHERITED".into()));
    assert_eq!(by_name["total"].value, edit::forms::Value::Text("KEEP_TOTAL".into()));
    assert_eq!(by_name["gp.mid"].value, edit::forms::Value::Text("KEEP_GP".into()), "clearing /DV shadowed live /V");
    assert_eq!(by_name["fo.live_fo"].value, edit::forms::Value::Text("KEEP_FORM_ONLY".into()));
    assert_eq!(by_name["fo.live_fo"].default, Some(edit::forms::Value::Text("KEEP_DEF".into())));
    // Cross-API parity: Inspector::form() must agree with edit::forms::fields() and see the inline named child.
    let ins_form = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(out)), None).unwrap().form();
    let ins_by_name: std::collections::HashMap<_, _> = ins_form.fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(ins_by_name["group.own"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_OWN"));
    assert_eq!(ins_by_name["group.inh"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_INHERITED"));
    assert_eq!(ins_by_name["group.split"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_INHERITED"));
    assert_eq!(ins_by_name["group.inchild"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_INHERITED"));
    assert_eq!(ins_by_name["total"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_TOTAL"));
    assert_eq!(ins_by_name["gp.mid"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_GP"));
    assert_eq!(ins_by_name["fo.live_fo"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_FORM_ONLY"));
    assert_eq!(ins_by_name["fo.live_fo"].default.as_ref().and_then(|v| v.as_str()), Some("KEEP_DEF"));

    // 2. Shared-value deduplication: pushing a large /V down to 80 surviving kids must NOT bloat output 80x.
    let big_val = "A".repeat(16_384);
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        Vec::new(), // placeholder for page 3
        stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
        obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        Vec::new(), // placeholder for hybrid 6
    ];
    let mut annots_refs = vec!["6 0 R".to_string()];
    let mut kid_refs = Vec::new();
    for i in 0..80 {
        let num = 7 + i;
        annots_refs.push(format!("{num} 0 R"));
        kid_refs.push(format!("{num} 0 R"));
        objs.push(obj(&format!("<< /Type /Annot /Subtype /Widget /T (k{i}) /Rect [100 10 120 20] /Parent 6 0 R >>")));
    }
    objs[2] = obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [{}] >>", annots_refs.join(" ")));
    objs[5] = obj(&format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (big) /V ({big_val}) /Rect [20 140 80 180] /Kids [{}] >>", kid_refs.join(" ")));
    let big_pdf = build(&objs, "");
    let big_out = redact_save(&big_pdf, &ask).unwrap();
    assert!(big_out.len() < big_pdf.len() * 3, "inherited value push-down bloated output: {} -> {}", big_pdf.len(), big_out.len());
    let big_reopened = edit::open(Arc::new(Bytes::Owned(big_out)), None, None).unwrap();
    let big_fields = edit::forms::fields(&big_reopened);
    assert!(big_fields.iter().any(|f| f.name == "big.k0" && f.value == edit::forms::Value::Text(big_val.clone())));

    // 3. Hardening regression cases:
    //    - Retained hybrid `/Kids` have actions swept (`sweep_actions` traverses retained hybrids)
    //    - Strict allowlist strips non-listed annotation/AF/metadata/private keys while keeping `/TU`
    //    - Retained hybrid leaves `/CO`
    //    - 3-level `G -> H -> C` shadowing preserves `C`'s inherited `/V` and `/DV`
    //    - Inherited `/RV` and `/I` are isolated independently (orphan cleared, sibling kept, `/Ch` shadowed with `[]`)
    //    - Inline named kid under redacted parent inherits grandparent `/V`; surviving inline named page widget inherits hybrid `/V`
    //    - Non-widget `/Text` annotation with `/Parent` does not keep orphan `/V` alive
    //    - Nested hit hybrids with only an inline surviving kid retain the outer hybrid
    //    - `/Kids`-only unnamed hit widget under inline unnamed intermediate triggers parent push-down
    //    - Shadowed `/Sig` field uses `/V null` (`signed == false`)
    let hard_bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 10 0 R 14 0 R 19 0 R 22 0 R 24 0 R 27 0 R 30 0 R] /CO [6 0 R] >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 8 0 R 9 0 R 11 0 R 12 0 R 13 0 R 16 0 R 17 0 R 18 0 R 20 0 R 21 0 R 23 0 R 24 0 R 25 0 R 28 0 R 29 0 R 31 0 R 32 0 R 33 0 R << /Type /Annot /Subtype /Widget /T (inpage) /Rect [150 100 190 120] /Parent 6 0 R >>] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: Hit hybrid with non-allowlisted keys (/AF, /CreationDate, /H, private key), /TU (KEEP_TIP),
            //    /V (KEEP_H6), split child 7 (not in /Annots, carries /A /Hide targeting dropped 9), surviving widget 8.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (h6) /TU (KEEP_TIP) /V (KEEP_H6) /Rect [20 140 80 180] /CreationDate (D:20260101000000Z) /H /I /CustomVendor (SECRET_VENDOR) /AF [<< /Type /Filespec /F (SECRET_AF.txt) >>] /Kids [7 0 R] >>"),
            // 7: Split child field (absent from /Annots) with /A hiding dropped hit widget 9.
            obj("<< /T (sub) /Parent 6 0 R /A << /S /Hide /T 9 0 R >> /Kids [8 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [100 10 140 30] /Parent 7 0 R >>"),
            // 9: Dropped non-retained hit widget holding SECRET_HIDDEN_TARGET.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (drop9) /Contents (SECRET_HIDDEN_TARGET) /Rect [20 140 80 180] >>"),
            // 10 -> 11 (hit hybrid, no own /V or /DV) -> 12 (surviving named child, no own /V or /DV) + inline named kid.
            obj("<< /FT /Tx /T (g3) /V (KEEP_G3) /DV (KEEP_G3_DV) /Kids [11 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (h3) /Parent 10 0 R /Rect [20 140 80 180] /Kids [12 0 R << /Type /Annot /Subtype /Widget /T (ink3) /Rect [150 10 190 30] >>] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (c3) /Parent 11 0 R /Rect [100 40 140 60] >>"),
            // 13: Orphan /RV + /I parent (obj 19) hit widget 20, plus non-widget /Text annot 21 pointing /Parent 19.
            // (13 is unused placeholder widget on page -> keep as dummy surviving text field)
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (pad) /Rect [150 40 190 60] >>"),
            // 14: Choice grandparent /V (B) /I [1] /Opt [(A) (B)] -> 15 (split field with hit unnamed 16 + live unnamed 17) & sibling 18 (own /V (B), inherits /I [1]).
            obj("<< /FT /Ch /T (chg) /Opt [(A) (B)] /V (B) /I [1] /DV (B) /Kids [15 0 R 18 0 R] >>"),
            obj("<< /T (redch) /Parent 14 0 R /Kids [16 0 R 17 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 15 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [100 70 140 90] /Parent 15 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (sibch) /V (B) /Rect [150 70 190 90] /Parent 14 0 R >>"),
            // 19: Orphan parent with /RV (SECRET_ORPH_RV) and /I [1], hit widget 20, and non-widget /Text annot 21 with /Parent 19.
            obj("<< /FT /Ch /T (orph_rvi) /Opt [(No) (Yes)] /RV (SECRET_ORPH_RV) /I [1] /Kids [20 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (leaf20) /Rect [20 140 80 180] /Parent 19 0 R >>"),
            obj("<< /Type /Annot /Subtype /Text /T (Author) /Contents (public note) /Rect [100 100 120 120] /Parent 19 0 R >>"),
            // 22 -> 23: /Kids-only unnamed hit widget 29 under inline unnamed intermediate inside 27.
            // 22: Orphan /V with /Text annot test covered above; use 22 as nested hit hybrid outer -> 23 hit hybrid inner -> inline kid.
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (nest_out) /V (KEEP_NEST) /Rect [20 140 80 180] /Kids [23 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (nest_in) /Parent 22 0 R /Rect [20 140 80 180] /Kids [<< /Type /Annot /Subtype /Widget /T (leaf_in) /Rect [150 130 190 150] >>] >>"),
            // 24: Hit hybrid with /V pointing to dropped widget 9 (must NOT resurrect 9 onto surviving child 25).
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (refdrop) /V 9 0 R /Rect [20 140 80 180] /Kids [25 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (rdc) /Rect [100 130 140 150] /Parent 24 0 R >>"),
            // 26: Unused dummy dict.
            obj("<< >>"),
            // 27: Parent with /Kids-only unnamed hit widget 29 (no /Parent) inside inline unnamed intermediate + surviving 28 + inline named child before it.
            obj("<< /FT /Tx /T (konly) /V (KEEP_KONLY) /Kids [28 0 R << /Type /Annot /Subtype /Widget /T (inpre) /Rect [150 160 190 180] >> << /Kids [29 0 R] >>] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (klive) /Rect [100 160 140 180] /Parent 27 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] >>"),
            // 30: Signature grandparent /V << /Type /Sig >> -> split redacted 34 (hit 31 + live 32) & surviving sibling 33.
            obj("<< /FT /Sig /T (sigg) /V << /Type /Sig /Filter /TestSig >> /Kids [34 0 R 33 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 34 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /Rect [100 180 140 195] /Parent 34 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (sigsib) /Rect [150 180 190 195] /Parent 30 0 R >>"),
            obj("<< /T (sigred) /Parent 30 0 R /Kids [31 0 R 32 0 R] >>"),
        ],
        "",
    );
    let hard_out = redact_save(&hard_bytes, &ask).unwrap();
    assert_eq!(leaks(&hard_out, None), Vec::<String>::new(), "hardening regression leaked SECRET");
    let hard_doc = edit::open(Arc::new(Bytes::Owned(hard_out.clone())), None, None).unwrap();
    assert!(edit::forms::calculation_order(&hard_doc).is_empty(), "retained hybrid should leave /CO");
    let h_fields = edit::forms::fields(&hard_doc);
    let h_by: std::collections::HashMap<_, _> = h_fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(h_by["h6.sub"].value, edit::forms::Value::Text("KEEP_H6".into()));
    assert_eq!(h_by["g3.h3.c3"].value, edit::forms::Value::Text("KEEP_G3".into()));
    assert_eq!(h_by["g3.h3.c3"].default, Some(edit::forms::Value::Text("KEEP_G3_DV".into())));
    assert_eq!(h_by["chg.redch"].value, edit::forms::Value::Choice(vec![]), "shadowed /Ch should be empty, not [\"\"]");
    assert_eq!(h_by["chg.redch"].default, None, "shadowed /Ch /DV should be None");
    assert!(h_by["chg.redch"].selected.is_empty(), "shadowed /Ch /I should be empty");
    assert_eq!(h_by["chg.sibch"].selected, vec![1], "surviving sibling /Ch /I must remain intact");
    assert_eq!(h_by["konly.klive"].value, edit::forms::Value::Text("KEEP_KONLY".into()));
    // Verify surviving inline page widget received pushed-down /V (KEEP_H6).
    let p0 = hard_doc.page(0).unwrap();
    let p0_annots = hard_doc.key(p0, b"Annots").map(|o| hard_doc.resolve(&o)).and_then(|o| o.as_array().cloned()).unwrap_or_default();
    let inpage_ok = p0_annots.iter().any(|a| {
        a.as_dict().is_some_and(|ad| {
            ad.get(b"T").and_then(|t| match hard_doc.resolve(t) { Obj::Str(s) => Some(s), _ => None }).as_deref() == Some(b"inpage")
                && ad.get(b"V").and_then(|v| match hard_doc.resolve(v) { Obj::Str(s) => Some(s), _ => None }).as_deref() == Some(b"KEEP_H6")
        })
    });
    assert!(inpage_ok, "surviving inline named page widget lost inherited /V");
    // Cross-API parity with Inspector::form().
    let h_ins = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(hard_out)), None).unwrap().form();
    let h_ins_by: std::collections::HashMap<_, _> = h_ins.fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(h_ins_by["h6.sub"].label.as_deref(), Some("KEEP_TIP"));
    assert_eq!(h_ins_by["g3.h3.c3"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_G3"));
    assert_eq!(h_ins_by["g3.h3.ink3"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_G3"));
    assert_eq!(h_ins_by["nest_out.nest_in.leaf_in"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_NEST"));
    assert_eq!(h_ins_by["konly.inpre"].value.as_ref().and_then(|v| v.as_str()), Some("KEEP_KONLY"));
    assert_eq!(h_ins_by["chg.redch"].selected, Vec::<usize>::new());
    assert_eq!(h_ins_by["chg.sibch"].selected, vec![1]);
    assert_eq!(h_ins_by["sigg.sigred"].signed, Some(false), "shadowed /Sig must not report signed");
    assert!(matches!(hard_doc.key(h_by["sigg.sigred"].field, b"V"), Some(Obj::Null)), "shadowed /Sig should use /V null");
    #[cfg(feature = "signing")]
    {
        let sig_fields = edit::certificate::fields_with_signatures(&hard_doc);
        let sigred = sig_fields.iter().find(|f| f.name == "sigg.sigred").unwrap();
        assert!(sigred.widgets.iter().all(|w| !w.signed), "shadowed /Sig widget must not be signed");
    }

    // 4. Term-redaction choice pair push-down block & remove_hidden_media /TU term stripping.
    let term_bytes = build(
        &[
            obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 8 0 R] >> >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] >>"),
            stream("", b"BT /F1 20 Tf 20 50 Td (public) Tj ET"),
            obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
            // 6: Hit choice hybrid with /Opt pair mapping code -> SECRET_DISPLAY.
            obj("<< /Type /Annot /Subtype /Widget /FT /Ch /T (chh) /Opt [[(c1) (SECRET_DISPLAY)]] /V (c1) /I [0] /Rect [20 140 80 180] /Kids [7 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (chc) /Rect [100 10 140 30] /Parent 6 0 R >>"),
            // 8: Hybrid widget attached via /IRT to hidden Movie 10; carries /TU (SECRET_CLIP_TIP).
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (mh) /TU (SECRET_CLIP_TIP) /Rect [100 50 140 70] /IRT 10 0 R /Kids [9 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Widget /T (mc) /V (KEEP_MC) /Rect [150 50 190 70] /Parent 8 0 R >>"),
            obj("<< /Type /Annot /Subtype /Movie /T (SECRET_CLIP) /Movie << /F << /Type /Filespec /F (SECRET_CLIP.mp4) >> >> /Rect [100 90 140 110] >>"),
        ],
        "",
    );
    let term_ask = Ask {
        terms: vec!["SECRET_DISPLAY".into(), "SECRET_CLIP".into()],
        remove_hidden: true,
        ..Ask::new(vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])])
    };
    let term_out = redact_save(&term_bytes, &term_ask).unwrap();
    let term_doc = edit::open(Arc::new(Bytes::Owned(term_out.clone())), None, None).unwrap();
    let term_fields = edit::forms::fields(&term_doc);
    let t_by: std::collections::HashMap<_, _> = term_fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(t_by["chh.chc"].value, edit::forms::Value::Choice(vec![]), "term-matching choice export must not push down");
    assert_eq!(t_by["mh.mc"].value, edit::forms::Value::Text("KEEP_MC".into()));
    assert!(!term_out.windows(b"SECRET_CLIP_TIP".len()).any(|w| w == b"SECRET_CLIP_TIP"), "remove_hidden_media left term-matching /TU on retained hybrid");
}

/// Sibling Form XObjects and ExtGState `/SMask /G` groups at the same nesting depth often reuse
/// the same resource name (`/F1`) for completely different fonts (1-byte WinAnsi vs 2-byte Type0,
/// inline dicts, unknown-width fonts, or Type 3 fonts). Font and Type 3 caches must never leak
/// across sibling scopes.
fn sibling_form_and_smask_scopes_do_not_collide_in_font_or_type3_caches() {
    let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0000> <00FF> <0000> endbfrange endcmap CMapName currentdict /CMap defineresource pop end end";
    // 1. Sibling indirect Form XObjects at depth 1: /Fm1 defines /F1 as 1-byte Helvetica, /Fm2
    // defines /F1 as a 2-byte Type0 Identity-H font drawing "keep SECRET tail" on one line.
    // Under /Fm1's cached 1-byte Helvetica metrics, "keep " (10 bytes) advances twice as far,
    // pushing "SECRET" out of the redaction box and misaligning surviving 2-byte CIDs.
    let type0_line = b"BT /F1 16 Tf 10 150 Td <006B00650065007000200053004500430052004500540020007400610069006C> Tj ET";
    let sibling_type0 = page_res(
        "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
        b"/Fm1 Do /Fm2 Do",
        vec![
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>",
                b"BT /F1 16 Tf 20 50 Td (alpha) Tj ET",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 8 0 R >> >>",
                type0_line,
            ),
            obj("<< /Type /Font /Subtype /Type0 /BaseFont /TestCID /Encoding /Identity-H /DescendantFonts [9 0 R] /ToUnicode 10 0 R >>"),
            obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestCID /CIDSystemInfo << /Registry (Test) /Ordering (Identity) /Supplement 0 >> /DW 600 >>"),
            stream("", cmap),
        ],
    );
    let areas = secret_areas(&sibling_type0, None);
    let out = redact_save(&sibling_type0, &Ask::new(areas)).unwrap();
    let raw = scan(&out, None);
    assert!(!holds(&raw, b"\0S\0E\0C\0R\0E\0T") && !holds(&raw, b"005300450043005200450054"), "sibling Form /F1 collision leaked 2-byte SECRET");
    assert!(!holds(&raw, b"\0C\0R\0E\0T") && !holds(&raw, b"0043005200450054"), "sibling Form /F1 collision leaked tail of 2-byte SECRET");
    let text = Document::from_bytes(out, None).unwrap().text_page(0).unwrap().text();
    assert!(!text.contains("SECRET") && !text.contains("ECRET"), "extracted text still contains SECRET: {text:?}");
    assert!(text.contains("keep") && text.contains("tail"), "surviving 2-byte text corrupted: {text:?}");
    assert!(text.contains("alpha"), "unrelated sibling form text missing: {text:?}");

    // 2. Sibling Form XObjects using inline (direct) /F1 dictionaries (no indirect Ref):
    // /Fm1 has inline Helvetica (known: true), /Fm2 has inline custom font without /Widths
    // (known: false, so any hit must remove the whole string rather than using Helvetica widths).
    let sibling_inline = page_res(
        "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
        b"/Fm1 Do /Fm2 Do",
        vec![
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>",
                b"BT /F1 16 Tf 20 50 Td (alpha) Tj ET",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /CustomNoWidths >> >> >>",
                b"BT /F1 20 Tf 20 150 Td (SECRET) Tj ET",
            ),
        ],
    );
    // Redact only the leading edge of SECRET (x 15..35): unknown-width font must drop the whole
    // string so "ECRET" cannot survive under Helvetica's cached metrics.
    let inline_out = redact_save(&sibling_inline, &Ask::new(vec![(0, vec![[15.0, 25.0, 35.0, 65.0]])])).unwrap();
    assert!(!holds(&scan(&inline_out, None), b"ECRET"), "inline sibling /F1 collision reused known Helvetica widths");

    // 3. Sibling Form XObjects where /Fm1 binds /F1 to Helvetica (type3 = None) and /Fm2 binds /F1
    // to a Type 3 font whose glyph square reaches into the redaction area.
    let sibling_type3 = page_res(
        "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
        b"/Fm1 Do /Fm2 Do",
        vec![
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>",
                b"BT /F1 16 Tf 20 170 Td (label) Tj ET",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 8 0 R >> >>",
                b"BT /F1 100 Tf 20 20 Td (a) Tj ET",
            ),
            obj("<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /sq 9 0 R >> /Encoding << /Type /Encoding /Differences [97 /sq] >> /FirstChar 97 /LastChar 97 /Widths [100] >>"),
            stream("", b"100 0 0 0 1000 1000 d1 0 0 1000 1000 re f"),
        ],
    );
    assert_eq!(pixel(&sibling_type3, None, 100, 120), [0, 0, 0], "Type 3 glyph square must render initially");
    // Redact the right half of the 100x100 square (PDF x 20..120, y 20..120 => page y 80..180)
    // so Helvetica's cached advance-center for 'a' (x ~47.8) stays outside the area; colliding
    // with /Fm1's Helvetica (t3 = None) would leave black ink unredacted at (100, 120).
    let t3_out = redact_save(&sibling_type3, &Ask::new(vec![(0, vec![[70.0, 75.0, 125.0, 185.0]])])).unwrap();
    assert_eq!(pixel(&t3_out, None, 100, 120), [255, 255, 255], "sibling Form /F1 collision skipped Type 3 glyph cut");
    assert_eq!(pixel(&t3_out, None, 50, 120), [0, 0, 0], "uncut half of Type 3 glyph should remain");

    // 4. Cross-scope collision between an ExtGState /SMask /G group (depth 1) and a sibling Form
    // XObject (depth 1) both binding /F1.
    let smask_and_form = page_res(
        "/Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R >> /XObject << /Fm2 8 0 R >>",
        b"q /GS1 gs Q /Fm2 Do",
        vec![
            obj("<< /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G 7 0 R >> >>"),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>",
                b"BT /F1 16 Tf 20 50 Td (mask) Tj ET",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 9 0 R >> >>",
                type0_line,
            ),
            obj("<< /Type /Font /Subtype /Type0 /BaseFont /TestCID /Encoding /Identity-H /DescendantFonts [10 0 R] /ToUnicode 11 0 R >>"),
            obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestCID /CIDSystemInfo << /Registry (Test) /Ordering (Identity) /Supplement 0 >> /DW 600 >>"),
            stream("", cmap),
        ],
    );
    let smask_areas = secret_areas(&smask_and_form, None);
    let smask_out = redact_save(&smask_and_form, &Ask::new(smask_areas)).unwrap();
    let smask_raw = scan(&smask_out, None);
    assert!(!holds(&smask_raw, b"\0C\0R\0E\0T") && !holds(&smask_raw, b"0043005200450054"), "SMask /G /F1 collision leaked sibling Form 2-byte SECRET");
    let smask_text = Document::from_bytes(smask_out, None).unwrap().text_page(0).unwrap().text();
    assert!(!smask_text.contains("SECRET") && !smask_text.contains("ECRET"), "SMask collision left SECRET in text: {smask_text:?}");
    assert!(smask_text.contains("keep") && smask_text.contains("tail"), "SMask collision corrupted surviving text: {smask_text:?}");
}

#[test]
fn redaction_leaves_nothing_in_any_channel() {
    let cases: &[(&str, fn())] = &[
        ("a_redacted_pages_thumbnail_goes", a_redacted_pages_thumbnail_goes),
        ("an_images_soft_mask_is_painted_too", an_images_soft_mask_is_painted_too),
        ("vector_graphics_under_an_area_are_removed", vector_graphics_under_an_area_are_removed),
        ("transformed_paths_with_holes_and_clips_keep_their_outside", transformed_paths_with_holes_and_clips_keep_their_outside),
        ("form_values_and_xfa_holding_the_text_are_cleared", form_values_and_xfa_holding_the_text_are_cleared),
        ("structure_and_marked_content_text_is_stripped", structure_and_marked_content_text_is_stripped),
        ("outline_titles_holding_the_text_are_cleaned_when_asked", outline_titles_holding_the_text_are_cleaned_when_asked),
        ("metadata_holding_the_text_is_cleaned_when_asked", metadata_holding_the_text_is_cleaned_when_asked),
        ("hidden_text_is_listed_when_not_removed", hidden_text_is_listed_when_not_removed),
        ("annotation_text_holding_the_text_is_cleaned_when_asked", annotation_text_holding_the_text_is_cleaned_when_asked),
        ("the_removed_words_width_isnt_kept_exactly", the_removed_words_width_isnt_kept_exactly),
        ("an_encrypted_documents_images_are_redacted", an_encrypted_documents_images_are_redacted),
        ("a_redacted_encrypted_document_stays_encrypted", a_redacted_encrypted_document_stays_encrypted),
        ("an_encrypted_documents_text_layer_is_saved_encrypted", an_encrypted_documents_text_layer_is_saved_encrypted),
        ("piece_info_holding_the_text_is_listed_and_removed", piece_info_holding_the_text_is_listed_and_removed),
        ("a_layer_named_with_the_text_is_listed_and_removed", a_layer_named_with_the_text_is_listed_and_removed),
        ("a_pages_own_metadata_holding_the_text_is_listed_and_removed", a_pages_own_metadata_holding_the_text_is_listed_and_removed),
        ("a_short_term_is_reported_not_silently_dropped", a_short_term_is_reported_not_silently_dropped),
        ("a_redacted_forms_original_goes", a_redacted_forms_original_goes),
        ("a_shared_forms_original_stays_only_for_another_page_that_draws_it", a_shared_forms_original_stays_only_for_another_page_that_draws_it),
        ("a_type3_glyph_reaching_into_an_area_is_cut", a_type3_glyph_reaching_into_an_area_is_cut),
        ("a_tiling_patterns_cell_under_an_area_goes", a_tiling_patterns_cell_under_an_area_goes),
        ("a_tiling_pattern_painting_only_under_an_area_goes", a_tiling_pattern_painting_only_under_an_area_goes),
        ("a_soft_mask_groups_text_under_an_area_goes", a_soft_mask_groups_text_under_an_area_goes),
        ("forms_nested_deeper_than_twelve_are_cut", forms_nested_deeper_than_twelve_are_cut),
        ("an_axial_shading_clipped_across_an_area_isnt_painted_there", an_axial_shading_clipped_across_an_area_isnt_painted_there),
        ("an_unclipped_shading_under_an_area_is_cut", an_unclipped_shading_under_an_area_is_cut),
        ("a_mesh_shading_under_an_area_is_cut", a_mesh_shading_under_an_area_is_cut),
        ("a_picture_lands_where_it_was_drawn_from_on_a_turned_page", a_picture_lands_where_it_was_drawn_from_on_a_turned_page),
        ("named_marked_content_properties_lose_their_text", named_marked_content_properties_lose_their_text),
        ("spoofed_actual_text_cannot_hide_secret_from_search_and_redaction", spoofed_actual_text_cannot_hide_secret_from_search_and_redaction),
        ("codes_counted_past_u32_max_dont_move_the_text", codes_counted_past_u32_max_dont_move_the_text),
        ("aliased_and_self_referential_resource_dicts_still_retire_secrets", aliased_and_self_referential_resource_dicts_still_retire_secrets),
        ("decoy_names_in_strings_comments_and_other_categories_dont_leak", decoy_names_in_strings_comments_and_other_categories_dont_leak),
        ("escaped_and_multi_source_shared_resources_retire_without_leaks", escaped_and_multi_source_shared_resources_retire_without_leaks),
        ("an_inherited_pages_tiling_pattern_replaced_under_same_name_retires_old_cell", an_inherited_pages_tiling_pattern_replaced_under_same_name_retires_old_cell),
        ("cyclic_direct_type3_and_extgstate_resources_terminate", cyclic_direct_type3_and_extgstate_resources_terminate),
        ("hundred_page_shared_resources_redaction_is_fast", hundred_page_shared_resources_redaction_is_fast),
        ("annotation_closure_preserves_unrelated_threads_and_closes_replies", annotation_closure_preserves_unrelated_threads_and_closes_replies),
        ("duplicate_kids_redacts_all_areas_without_overwriting", duplicate_kids_redacts_all_areas_without_overwriting),
        ("direct_redact_is_transactional_and_records_rewrite_state", direct_redact_is_transactional_and_records_rewrite_state),
        ("annotation_closure_handles_minimal_seeds_indirect_media_and_chained_annots", annotation_closure_handles_minimal_seeds_indirect_media_and_chained_annots),
        ("form_scrub_handles_multisource_choice_i_co_and_parent_only_widgets", form_scrub_handles_multisource_choice_i_co_and_parent_only_widgets),
        ("action_sweep_covers_all_owners_and_preserves_live_targets", action_sweep_covers_all_owners_and_preserves_live_targets),
        ("audit_hardening_form_and_action_edge_cases", audit_hardening_form_and_action_edge_cases),
        ("hybrid_parents_and_inherited_field_values_are_isolated", hybrid_parents_and_inherited_field_values_are_isolated),
        ("sibling_form_and_smask_scopes_do_not_collide_in_font_or_type3_caches", sibling_form_and_smask_scopes_do_not_collide_in_font_or_type3_caches),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
