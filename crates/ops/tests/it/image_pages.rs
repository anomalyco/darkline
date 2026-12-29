use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, Anchor, ImageInput, ImageStampSpec, Op, PageSize, PlaceOpts, SaveOptions, picture};
use std::sync::Arc;

fn quadrant_pixels() -> Vec<u8> {
    // Four shades, read left to right across the top, then across the bottom (32 x 16).
    (0..16).flat_map(|y| (0..32).map(move |x| [32, 96, 160, 224][y / 8 * 2 + x / 16])).collect()
}

fn exif_le(orientation: u8) -> Vec<u8> {
    let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
    exif
}

fn exif_be(orientation: u8) -> Vec<u8> {
    let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
    exif.extend_from_slice(&[0, orientation, 0, 0, 0, 0, 0, 0]);
    exif
}

fn encode_jpeg(pixels: &[u8], w: u16, h: u16, app1: &[&[u8]], density: Option<jpeg_encoder::Density>) -> Vec<u8> {
    let mut jpeg = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, 90);
    if let Some(d) = density {
        encoder.set_density(d);
    }
    for seg in app1 {
        encoder.add_app_segment(1, seg).unwrap();
    }
    encoder.encode(pixels, w, h, jpeg_encoder::ColorType::Luma).unwrap();
    jpeg
}

fn sample_shades(pdf: Vec<u8>) -> ((u32, u32), [u8; 4]) {
    let doc = Document::from_bytes(pdf, None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let (w, h) = (page.width, page.height);
    let shades = [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| page.data[((y * h / 4 * w + x * w / 4) * 4) as usize] / 64);
    ((w, h), shades)
}

#[test]
fn jpeg_pages_follow_exif_orientation_without_reencoding() {
    let pixels = quadrant_pixels();
    for (orientation, expected) in [
        (1, [0, 1, 2, 3]), (2, [1, 0, 3, 2]), (3, [3, 2, 1, 0]), (4, [2, 3, 0, 1]),
        (5, [0, 2, 1, 3]), (6, [2, 0, 3, 1]), (7, [3, 1, 2, 0]), (8, [1, 3, 0, 2]),
    ] {
        let exif = exif_le(orientation);
        let jpeg = encode_jpeg(&pixels, 32, 16, &[&exif], None);
        let input = ImageInput { name: "photo.jpg".into(), bytes: jpeg };
        let doc = edit::images_to_pdf(std::slice::from_ref(&input), PageSize::Fit { dpi: Some(72.0) }).unwrap();
        let pdf = doc.to_bytes(&SaveOptions::default()).unwrap();
        assert!(pdf.windows(input.bytes.len()).any(|w| w == input.bytes));
        let ((w, h), shades) = sample_shades(pdf);
        assert_eq!((w, h), if orientation >= 5 { (16, 32) } else { (32, 16) });
        assert_eq!(shades, expected, "orientation {orientation}");
    }
}

#[test]
fn jpeg_exif_edge_cases_anisotropic_dpi_and_page_placement() {
    let pixels = quadrant_pixels();
    let xmp = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>";
    let be6 = exif_be(6);
    let le3 = exif_le(3);

    // Big-endian TIFF after XMP APP1, followed by a second Exif APP1 (first valid Exif wins).
    let multi = encode_jpeg(&pixels, 32, 16, &[xmp, &be6, &le3], None);
    let doc = edit::images_to_pdf(&[ImageInput { name: "multi.jpg".into(), bytes: multi }], PageSize::Fit { dpi: Some(72.0) }).unwrap();
    let ((w, h), shades) = sample_shades(doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (16, 32));
    assert_eq!(shades, [2, 0, 3, 1]);

    // Padding 0xFF fill bytes before APP1 and APP1 placed after SOF still resolve orientation 6.
    let mut base = encode_jpeg(&pixels, 32, 16, &[], None);
    let sos = base.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let mut app1 = vec![0xFF, 0xFF, 0xFF, 0xE1];
    app1.extend_from_slice(&((be6.len() + 2) as u16).to_be_bytes());
    app1.extend_from_slice(&be6);
    base.splice(sos..sos, app1);
    let doc = edit::images_to_pdf(&[ImageInput { name: "after_sof.jpg".into(), bytes: base }], PageSize::Fit { dpi: Some(72.0) }).unwrap();
    let ((w, h), shades) = sample_shades(doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (16, 32));
    assert_eq!(shades, [2, 0, 3, 1]);

    // Truncated IFD with huge entry count does not panic and still falls back cleanly (or reads earlier entry).
    let huge_count_empty = b"Exif\0\0II*\0\x08\0\0\0\xff\xff\x01\x02";
    let bad = encode_jpeg(&pixels, 32, 16, &[huge_count_empty], None);
    let doc = edit::images_to_pdf(&[ImageInput { name: "bad.jpg".into(), bytes: bad }], PageSize::Fit { dpi: Some(72.0) }).unwrap();
    let ((w, h), shades) = sample_shades(doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (32, 16));
    assert_eq!(shades, [0, 1, 2, 3]);

    // Anisotropic JFIF resolution (144 x 72 dpi) with orientation 6 swaps X/Y DPI along with W/H:
    // raw 32x16 @ 144x72 dpi is 16x16 pt; rotated 90 CW is still 16x16 pt (upright 16 px @ 72 dpi x 32 px @ 144 dpi).
    let aniso = encode_jpeg(&pixels, 32, 16, &[&be6], Some(jpeg_encoder::Density::Inch { x: 144, y: 72 }));
    let doc = edit::images_to_pdf(&[ImageInput { name: "aniso.jpg".into(), bytes: aniso.clone() }], PageSize::Fit { dpi: None }).unwrap();
    let ((w, h), shades) = sample_shades(doc.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (16, 16));
    assert_eq!(shades, [2, 0, 3, 1]);
    assert_eq!(picture::natural_size("aniso.jpg", &aniso).unwrap(), [16.0, 16.0]);

    // Op::AddImage (including moving via set_rect) and Op::StampImage honor EXIF orientation too.
    let img6 = picture::ImageData { name: "o6.jpg".into(), bytes: Arc::new(encode_jpeg(&pixels, 32, 16, &[&be6], Some(jpeg_encoder::Density::Inch { x: 72, y: 72 }))) };
    assert_eq!(picture::natural_size(&img6.name, &img6.bytes).unwrap(), [16.0, 32.0]);
    let mut d = edit::new_blank(1, [16.0, 32.0]).unwrap();
    d.apply(Op::AddImage { page: 0, rect: [0.0, 0.0, 8.0, 16.0], image: img6.clone(), id: "p1".into(), opts: PlaceOpts::default() }).unwrap();
    d.apply(Op::MoveImage { page: 0, id: "p1".into(), rect: [0.0, 0.0, 16.0, 32.0] }).unwrap();
    let ((w, h), shades) = sample_shades(d.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (16, 32));
    assert_eq!(shades, [2, 0, 3, 1]);

    let mut d = edit::new_blank(1, [16.0, 32.0]).unwrap();
    let spec = ImageStampSpec { scale: 1.0, opacity: 1.0, rotate: 0.0, anchor: Anchor::Center, margin: 0.0, offset: (0.0, 0.0), origin: None, under: false, ocg: None, artifact_subtype: None };
    d.apply(Op::StampImage { pages: vec![0], image: img6.clone(), spec }).unwrap();
    let ((w, h), shades) = sample_shades(d.to_bytes(&SaveOptions::default()).unwrap());
    assert_eq!((w, h), (16, 32));
    assert_eq!(shades, [2, 0, 3, 1]);

    // Single-axis JFIF DPI (only Ydensity > 1) mirrors symmetrically instead of distorting aspect ratio.
    let single_y = encode_jpeg(&pixels, 32, 16, &[], Some(jpeg_encoder::Density::Inch { x: 1, y: 144 }));
    assert_eq!(picture::natural_size("sy.jpg", &single_y).unwrap(), [16.0, 8.0]);

    // Op::ReplacePageImage honors EXIF orientation when replacing upright -> EXIF-6 -> upright.
    let upright = picture::ImageData { name: "o1.jpg".into(), bytes: Arc::new(encode_jpeg(&pixels, 32, 16, &[], None)) };
    let mut d = edit::images_to_pdf(&[ImageInput { name: "o1.jpg".into(), bytes: upright.bytes.as_ref().clone() }], PageSize::Fit { dpi: Some(72.0) }).unwrap();
    d.apply(Op::ReplacePageImage { page: 0, index: 0, image: img6 }).unwrap();
    assert_eq!(sample_shades(d.to_bytes(&SaveOptions::default()).unwrap()).1, [2, 0, 3, 1]);
    d.apply(Op::ReplacePageImage { page: 0, index: 0, image: upright }).unwrap();
    assert_eq!(sample_shades(d.to_bytes(&SaveOptions::default()).unwrap()).1, [0, 1, 2, 3]);
}