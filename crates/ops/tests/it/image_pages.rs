use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, ImageInput, PageSize, SaveOptions};

#[test]
fn jpeg_pages_follow_exif_orientation_without_reencoding() {
    // Four shades, read left to right across the top, then across the bottom.
    let pixels: Vec<u8> = (0..16).flat_map(|y| (0..32).map(move |x| [32, 96, 160, 224][y / 8 * 2 + x / 16])).collect();
    for (orientation, expected) in [
        (1, [0, 1, 2, 3]), (2, [1, 0, 3, 2]), (3, [3, 2, 1, 0]), (4, [2, 3, 0, 1]),
        (5, [0, 2, 1, 3]), (6, [2, 0, 3, 1]), (7, [3, 1, 2, 0]), (8, [1, 3, 0, 2]),
    ] {
        // Little-endian TIFF with one SHORT in the first directory, Orientation.
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
        let mut jpeg = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, 90);
        encoder.add_app_segment(1, &exif).unwrap();
        encoder.encode(&pixels, 32, 16, jpeg_encoder::ColorType::Luma).unwrap();
        let input = ImageInput { name: "photo.jpg".into(), bytes: jpeg };
        let doc = edit::images_to_pdf(std::slice::from_ref(&input), PageSize::Fit { dpi: Some(72.0) }).unwrap();
        let pdf = doc.to_bytes(&SaveOptions::default()).unwrap();
        assert!(pdf.windows(input.bytes.len()).any(|w| w == input.bytes));
        let doc = Document::from_bytes(pdf, None).unwrap();
        let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        let (w, h) = (page.width, page.height);
        assert_eq!((w, h), if orientation >= 5 { (16, 32) } else { (32, 16) });
        let shades = [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| page.data[((y * h / 4 * w + x * w / 4) * 4) as usize] / 64);
        assert_eq!(shades, expected, "orientation {orientation}");
    }
}
