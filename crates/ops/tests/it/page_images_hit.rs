//! Page-coordinate image hit-testing and extraction (rotated, cropped, clipped, overlapping,
//! repeated XObjects, and OCG layer visibility).

use reader_core::Document;
use reader_ops::inspect::{ExtractMode, Inspector, PixelData};
use std::collections::HashSet;
use std::sync::Mutex;

struct PdfBuilder {
    objs: Vec<Vec<u8>>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self { objs: Vec::new() }
    }
    fn add(&mut self, body: impl Into<Vec<u8>>) -> usize {
        self.objs.push(body.into());
        self.objs.len()
    }
    fn finish(self, root_id: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::with_capacity(self.objs.len());
        for (i, body) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", self.objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n", self.objs.len() + 1).as_bytes());
        out
    }
}

fn stream_obj(dict_extra: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict_extra} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn rgb_image_obj(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        data.extend_from_slice(&rgb);
    }
    stream_obj(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8"), &data)
}

fn jpeg_image_obj(w: u16, h: u16, rgb: [u8; 3]) -> (Vec<u8>, Vec<u8>) {
    let mut raw = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
    for _ in 0..(usize::from(w) * usize::from(h)) {
        raw.extend_from_slice(&rgb);
    }
    let mut jpg = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut jpg, 90);
    enc.encode(&raw, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
    let obj = stream_obj(
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"),
        &jpg,
    );
    (obj, jpg)
}

#[test]
fn page_image_hit_testing_covers_rotations_crops_clips_stacking_and_extraction() {
    let mut b = PdfBuilder::new();
    let (jpg_obj, jpg_bytes) = jpeg_image_obj(16, 12, [210, 40, 50]);
    let im_jpg = b.add(jpg_obj);
    let im_rgb = b.add(rgb_image_obj(8, 8, [30, 120, 220]));

    // Page 0: 400x500 upright.
    // - Bottom image (im_jpg) at PDF [40, 300, 240, 420] -> page space [40, 80, 240, 200]
    // - Overlapping top image (im_rgb) at PDF [180, 340, 300, 440] -> page space [180, 60, 300, 160]
    // - Repeated im_jpg at PDF [40, 40, 140, 100] -> page space [40, 400, 140, 460]
    // - Clipped im_rgb at PDF [240, 40, 360, 160] clipped to left half PDF [240, 40, 300, 160]
    //   -> visible page space [240, 340, 300, 460]
    let c0 = b.add(stream_obj(
        "",
        b"q 200 0 0 120 40 300 cm /Im1 Do Q\n\
          q 120 0 0 100 180 340 cm /Im2 Do Q\n\
          q 100 0 0 60 40 40 cm /Im1 Do Q\n\
          q 240 40 60 120 re W n 120 0 0 120 240 40 cm /Im2 Do Q\n",
    ));

    // Page 1: MediaBox [0 0 400 500], /Rotate 90 -> rendered dimensions 500x400.
    // PDF user-space [40, 300, 140, 420] (w=100, h=120):
    // After 90 deg CW rotation, y_pdf=300..420 becomes x_page=300..420, x_pdf=40..140 becomes y_page=40..140.
    let c1 = b.add(stream_obj("", b"q 100 0 0 120 40 300 cm /Im1 Do Q\n"));

    // Page 2: MediaBox [0 0 500 600], CropBox [100 100 400 500] -> displayed 300x400.
    // Image at PDF [150, 300, 250, 400] -> page space [50, 100, 150, 200].
    let c2 = b.add(stream_obj("", b"q 100 0 0 100 150 300 cm /Im2 Do Q\n"));

    // Page 3: 45-degree rotated image centred around (200, 200) on 400x400 page.
    // Unit square transformed by scale 100, rotate 45 deg: c = s = 70.7107.
    let c3 = b.add(stream_obj("", b"q 70.7107 70.7107 -70.7107 70.7107 200 129.2893 cm /Im1 Do Q\n"));

    let res = format!("<< /XObject << /Im1 {im_jpg} 0 R /Im2 {im_rgb} 0 R >> >>");
    let pages_id = b.objs.len() + 5;
    let p0 = b.add(format!("<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 400 500] /Resources {res} /Contents {c0} 0 R >>"));
    let p1 = b.add(format!("<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 400 500] /Rotate 90 /Resources {res} /Contents {c1} 0 R >>"));
    let p2 = b.add(format!("<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 500 600] /CropBox [100 100 400 500] /Resources {res} /Contents {c2} 0 R >>"));
    let p3 = b.add(format!("<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 400 400] /Resources {res} /Contents {c3} 0 R >>"));
    let actual_pages = b.add(format!("<< /Type /Pages /Kids [{p0} 0 R {p1} 0 R {p2} 0 R {p3} 0 R] /Count 4 >>"));
    assert_eq!(actual_pages, pages_id);
    let catalog = b.add(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
    let pdf = b.finish(catalog);

    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");

    // Page 0: non-overlapping region hits Im1, overlapping region hits topmost Im2, margin misses.
    let hit_jpg = insp.image_at(0, [80.0, 140.0]).unwrap().expect("hit bottom jpeg");
    assert_eq!(hit_jpg.ordinal, 1);
    assert!(hit_jpg.upright);
    assert!(!hit_jpg.clipped);

    let hit_top = insp.image_at(0, [210.0, 120.0]).unwrap().expect("hit overlapping top rgb");
    assert_eq!(hit_top.ordinal, 2);
    assert_ne!(hit_top.info.id, hit_jpg.info.id);

    assert!(insp.image_at(0, [10.0, 10.0]).unwrap().is_none(), "margin must miss");

    // Repeated XObject on same page is hit-testable with distinct ordinal.
    let hit_rep = insp.image_at(0, [90.0, 430.0]).unwrap().expect("hit repeated jpeg");
    assert_eq!(hit_rep.ordinal, 3);
    assert_eq!(hit_rep.info.id, hit_jpg.info.id);

    // Clipped image: inside visible half hits with clipped=true; outside clip misses.
    let hit_clip = insp.image_at(0, [270.0, 400.0]).unwrap().expect("hit visible half of clipped image");
    assert!(hit_clip.clipped);
    assert!(insp.image_at(0, [330.0, 400.0]).unwrap().is_none(), "clipped-away half must miss");

    // Original extraction returns exact stored JPEG bytes; decoded returns raw pixels.
    let (_, orig) = insp.extract_image(0, &hit_jpg.info.id, ExtractMode::Original, None).unwrap().expect("extract jpeg");
    match orig {
        PixelData::Encoded { bytes, ext } => {
            assert_eq!(ext, "jpg");
            assert_eq!(bytes, jpg_bytes);
        }
        PixelData::Raw { .. } => panic!("expected original JPEG bytes"),
    }
    let (_, dec) = insp.extract_image(0, &hit_jpg.info.id, ExtractMode::Decoded, None).unwrap().expect("decode jpeg");
    match dec {
        PixelData::Raw { width, height, channels, .. } => {
            assert_eq!((width, height), (16, 12));
            assert_eq!(channels, 3);
        }
        PixelData::Encoded { .. } => panic!("expected decoded raw pixels"),
    }

    // Page 1 (/Rotate 90): hits rotated position, marks upright=false, misses unrotated spot.
    let sz1 = doc.page_size(1).unwrap();
    assert!((sz1.w - 500.0).abs() < 1.0 && (sz1.h - 400.0).abs() < 1.0);
    let hit_rot = insp.image_at(1, [360.0, 90.0]).unwrap().expect("hit on rotated page");
    assert!(!hit_rot.upright);
    assert!(!hit_rot.clipped);
    assert!(insp.image_at(1, [80.0, 140.0]).unwrap().is_none(), "unrotated coords must miss on rotated page");

    // Page 2 (CropBox [100 100 400 500]): hits shifted page-space coords [50..150, 100..200].
    let hit_crop = insp.image_at(2, [100.0, 150.0]).unwrap().expect("hit on cropped page");
    assert!(hit_crop.upright);
    assert!(insp.image_at(2, [200.0, 350.0]).unwrap().is_none(), "raw media coords must miss on cropped page");

    // Page 3 (45-degree rotated diamond): center hits, empty bbox corner misses!
    let hit_diag = insp.image_at(3, [200.0, 200.0]).unwrap().expect("hit center of 45-deg image");
    assert!(!hit_diag.upright);
    let [bx0, by0, _, _] = hit_diag.placement.bbox;
    assert!(
        insp.image_at(3, [bx0 + 3.0, by0 + 3.0]).unwrap().is_none(),
        "empty corner of rotated image bbox must miss"
    );
}

#[test]
fn page_image_hit_testing_respects_ocg_layer_visibility() {
    let mut b = PdfBuilder::new();
    let im = b.add(rgb_image_obj(8, 8, [200, 60, 60]));
    let ocg = b.add("<< /Type /OCG /Name (PhotoLayer) >>");
    let content = b.add(stream_obj("", b"/OC /L1 BDC q 120 0 0 120 50 200 cm /Im1 Do Q EMC\n"));
    let pages_id = b.objs.len() + 2;
    let page = b.add(format!(
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 300 400] /Resources << /XObject << /Im1 {im} 0 R >> /Properties << /L1 {ocg} 0 R >> >> /Contents {content} 0 R >>"
    ));
    let actual_pages = b.add(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    assert_eq!(actual_pages, pages_id);
    let catalog = b.add(format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << /OCGs [{ocg} 0 R] /D << /ON [{ocg} 0 R] /Order [{ocg} 0 R] >> >> >>"
    ));
    let pdf = b.finish(catalog);

    let doc = Document::from_bytes(pdf, None).expect("open layered pdf");
    let layer_id = doc.layers().expect("layers").groups[0].id;

    // Layer ON: hits image at page space [110, 140].
    let insp_on = Inspector::from_document(&doc).unwrap();
    assert!(insp_on.image_at(0, [110.0, 140.0]).unwrap().is_some());

    // Turn layer OFF: hit-testing must not find the hidden image.
    doc.set_layer_visible(layer_id, false);
    let insp_off = Inspector::from_document(&doc).unwrap();
    assert!(insp_off.image_at(0, [110.0, 140.0]).unwrap().is_none());
}

fn finish_with_pages(mut b: PdfBuilder, pages: Vec<String>, pages_extra: &str, catalog_extra: &str) -> Vec<u8> {
    let pages_id = b.objs.len() + pages.len() + 1;
    let mut kids = Vec::with_capacity(pages.len());
    for page in pages {
        let page = page.replace("{PARENT}", &format!("{pages_id} 0 R"));
        kids.push(format!("{} 0 R", b.add(page)));
    }
    let actual_pages = b.add(format!("<< /Type /Pages /Kids [{}] /Count {} {pages_extra} >>", kids.join(" "), kids.len()));
    assert_eq!(actual_pages, pages_id);
    let catalog = b.add(format!("<< /Type /Catalog /Pages {pages_id} 0 R {catalog_extra} >>"));
    b.finish(catalog)
}

#[test]
fn inline_image_operators_after_sign_and_dot_are_detected() {
    let mut b = PdfBuilder::new();
    let c0 = b.add(stream_obj("", b"q 40 0 0 30 50 60 cm\n-BI /W 1 /H 1 /CS /G /BPC 8 ID \x80 EI Q\n"));
    let c1 = b.add(stream_obj("", b"q 40 0 0 30 100 60 cm\n.BI /W 1 /H 1 /CS /G /BPC 8 ID \x80 EI Q\n"));
    let pdf = finish_with_pages(
        b,
        vec![
            format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Contents {c0} 0 R >>"),
            format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Contents {c1} 0 R >>"),
        ],
        "",
        "",
    );

    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let already = Mutex::new(HashSet::new());

    let page = insp.page_images(0, None, &already).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, "inline-p1-1");
    assert_eq!(page.images.len(), 1);
    assert!(page.images[0].inline);
    assert_eq!((page.images[0].width, page.images[0].height), (1, 1));
    let hit = insp.image_at(0, [70.0, 125.0]).unwrap().expect("sign-prefixed inline image hit");
    assert_eq!(hit.info.id, "inline-p1-1");

    let page = insp.page_images(1, None, &already).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, "inline-p2-1");
    assert_eq!(page.images.len(), 1);
    assert!(page.images[0].inline);
    let hit = insp.image_at(1, [120.0, 125.0]).unwrap().expect("dot-prefixed inline image hit");
    assert_eq!(hit.info.id, "inline-p2-1");
}

#[test]
fn inline_ap_state_streams_with_shared_annotation_id_do_not_collide() {
    let mut b = PdfBuilder::new();
    let off_stream = stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 100 100]", b"q Q");
    let yes_stream = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100]",
        b"q 60 0 0 60 10 10 cm BI /W 1 /H 1 /CS /G /BPC 8 ID \x80 EI Q",
    );
    let mut annot = b"<< /Type /Annot /Subtype /Square /Rect [50 50 150 150] /AS /Yes /AP << /N << /Off ".to_vec();
    annot.extend_from_slice(&off_stream);
    annot.extend_from_slice(b" /Yes ");
    annot.extend_from_slice(&yes_stream);
    annot.extend_from_slice(b" >> >> >>");
    let annot = b.add(annot);
    let pdf = finish_with_pages(
        b,
        vec![format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Annots [{annot} 0 R] >>")],
        "",
        "",
    );

    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, "inline-p1-1");
    assert_eq!(page.images.len(), 1);
    assert!(page.images[0].inline);
    let hit = insp.image_at(0, [90.0, 110.0]).unwrap().expect("inline image in selected AP state");
    assert_eq!(hit.info.id, "inline-p1-1");
}

#[test]
fn synthesized_appearance_da_cannot_inject_image_resource() {
    let mut b = PdfBuilder::new();
    let bg = b.add(rgb_image_obj(2, 2, [10, 120, 220]));
    let injected = b.add(rgb_image_obj(3, 3, [220, 20, 20]));
    let font = b.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = b.add(stream_obj("", b"q 50 0 0 50 20 20 cm /Bg Do Q"));
    let free = b.add("<< /Type /Annot /Subtype /FreeText /Rect [50 130 250 160] /Contents (Hello) /DA (/X\\000/Im0\\000Do 12 Tf 0 g) >>");
    let widget = b.add("<< /Type /Annot /Subtype /Widget /FT /Tx /V (World) /Rect [50 170 250 200] /DA (/X\\000/Im0\\000Do 12 Tf 0 g) >>");
    let catalog = format!("/AcroForm << /DR << /Font << /X#00#2FIm0#00Do {font} 0 R >> /XObject << /Im0 {injected} 0 R >> >> >>");
    let pdf = finish_with_pages(
        b,
        vec![format!(
            "<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 300 300] /Resources << /XObject << /Bg {bg} 0 R >> >> /Contents {content} 0 R /Annots [{free} 0 R {widget} 0 R] >>"
        )],
        "",
        &catalog,
    );

    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{bg} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!(page.images[0].id, format!("{bg} 0"));
    let hits = insp.page_image_hits(0).unwrap();
    assert_eq!(hits.len(), 1);
    let injected_id = format!("{injected} 0");
    assert!(hits.iter().all(|h| h.info.id != injected_id));
}

#[test]
fn page_image_probe_handles_empty_pages_and_resource_images() {
    // Empty text-only page: no placements, images, pixels or hits.
    let mut b = PdfBuilder::new();
    let font = b.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let text = b.add(stream_obj("", b"BT /F1 12 Tf 72 700 Td (Hello) Tj ET"));
    let pdf = finish_with_pages(
        b,
        vec![format!(
            "<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 300 300] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {text} 0 R >>"
        )],
        "",
        "",
    );
    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert!(page.placements.is_empty() && page.images.is_empty() && page.pixels.is_empty());
    assert!(insp.page_image_hits(0).unwrap().is_empty());

    // Direct Image XObject.
    let mut b = PdfBuilder::new();
    let im = b.add(rgb_image_obj(4, 3, [30, 80, 160]));
    let content = b.add(stream_obj("", b"q 60 0 0 45 30 40 cm /Im0 Do Q"));
    let pdf = finish_with_pages(
        b,
        vec![format!(
            "<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Resources << /XObject << /Im0 {im} 0 R >> >> /Contents {content} 0 R >>"
        )],
        "",
        "",
    );
    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{im} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!(page.images[0].id, format!("{im} 0"));
    assert_eq!((page.images[0].width, page.images[0].height), (4, 3));
    assert_eq!(insp.page_image_hits(0).unwrap().len(), 1);

    // Nested Form XObjects down to an Image XObject.
    let mut b = PdfBuilder::new();
    let im = b.add(rgb_image_obj(2, 2, [200, 120, 20]));
    let inner = b.add(stream_obj(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /Im0 {im} 0 R >> >>"),
        b"q 10 0 0 10 0 0 cm /Im0 Do Q",
    ));
    let outer = b.add(stream_obj(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /Fm1 {inner} 0 R >> >>"),
        b"/Fm1 Do",
    ));
    let content = b.add(stream_obj("", b"q 5 0 0 5 20 20 cm /Fm0 Do Q"));
    let pdf = finish_with_pages(
        b,
        vec![format!(
            "<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Resources << /XObject << /Fm0 {outer} 0 R >> >> /Contents {content} 0 R >>"
        )],
        "",
        "",
    );
    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{im} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!(insp.page_image_hits(0).unwrap().len(), 1);

    // Inherited /Resources on the parent /Pages node.
    let mut b = PdfBuilder::new();
    let im = b.add(rgb_image_obj(2, 2, [90, 190, 40]));
    let content = b.add(stream_obj("", b"q 40 0 0 30 20 30 cm /Im0 Do Q"));
    let pdf = finish_with_pages(
        b,
        vec![format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Contents {content} 0 R >>")],
        &format!("/Resources << /XObject << /Im0 {im} 0 R >> >>"),
        "",
    );
    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let page = insp.page_images(0, None, &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{im} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!(insp.page_image_hits(0).unwrap().len(), 1);
}

#[test]
fn page_image_probe_covers_forms_appearances_and_movie_posters() {
    let mut b = PdfBuilder::new();
    let form_image = b.add(rgb_image_obj(2, 2, [10, 200, 100]));
    let ap_form = b.add(stream_obj(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /Im0 {form_image} 0 R >> >>"),
        b"q 100 0 0 100 0 0 cm /Im0 Do Q",
    ));
    let direct_image = b.add(rgb_image_obj(3, 3, [180, 60, 90]));
    let poster = b.add(rgb_image_obj(4, 2, [40, 40, 40]));
    let form_annot = b.add(format!("<< /Type /Annot /Subtype /Stamp /Rect [20 20 120 120] /AP << /N {ap_form} 0 R >> >>"));
    let direct_annot = b.add(format!("<< /Type /Annot /Subtype /Stamp /Rect [30 30 90 90] /AP << /N {direct_image} 0 R >> >>"));
    let movie_annot = b.add(format!("<< /Type /Annot /Subtype /Movie /Rect [40 40 140 140] /Movie << /Poster {poster} 0 R >> >>"));
    let pdf = finish_with_pages(
        b,
        vec![
            format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Annots [{form_annot} 0 R] >>"),
            format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Annots [{direct_annot} 0 R] >>"),
            format!("<< /Type /Page /Parent {{PARENT}} /MediaBox [0 0 200 200] /Annots [{movie_annot} 0 R] >>"),
        ],
        "",
        "",
    );

    let doc = Document::from_bytes(pdf, None).expect("open pdf");
    let insp = Inspector::from_document(&doc).expect("inspector from document");
    let already = Mutex::new(HashSet::new());

    // Page 0: Form appearance drawing an Image XObject.
    let page = insp.page_images(0, None, &already).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{form_image} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!(insp.page_image_hits(0).unwrap().len(), 1);

    // Page 1: direct /Subtype /Image appearance.
    let page = insp.page_images(1, None, &already).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{direct_image} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!((page.images[0].width, page.images[0].height), (3, 3));
    assert_eq!(insp.page_image_hits(1).unwrap().len(), 1);

    // Page 2: Movie annotation's /Poster without /AP.
    let page = insp.page_images(2, None, &already).unwrap();
    assert_eq!(page.placements.len(), 1);
    assert_eq!(page.placements[0].image, format!("{poster} 0"));
    assert_eq!(page.images.len(), 1);
    assert_eq!((page.images[0].width, page.images[0].height), (4, 2));
    assert_eq!(insp.page_image_hits(2).unwrap().len(), 1);
}