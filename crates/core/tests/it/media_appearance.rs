//! The static look of media annotations without an appearance stream: a Sound annotation's
//! standard Speaker and Mic icons, a Movie annotation's `/Movie /Poster` image, and an image
//! XObject attached directly as `/AP /N`. A Screen without `/AP` draws nothing, and a
//! degenerate appearance box is skipped rather than scaled by infinity.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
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

fn obj(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// An 8 x 8 image of one RGB colour.
fn image(r: u8, g: u8, b: u8) -> Vec<u8> {
    let data: Vec<u8> = (0..64).flat_map(|_| [r, g, b]).collect();
    stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8", &data)
}

/// One 200 x 200 page with `annots` and the objects they refer to.
fn page(annots: &[&str], extra: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [{}] >>", annots.join(" "))),
    ];
    objs.extend(extra);
    pdf(&objs)
}

fn render(bytes: &[u8]) -> Bitmap {
    let doc = Document::from_bytes(bytes.to_vec(), None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

/// Dark pixels in a half-open pixel rectangle.
fn ink(b: &Bitmap, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * b.width + x) * 4) as usize;
            if b.data[i] < 250 || b.data[i + 1] < 250 || b.data[i + 2] < 250 {
                n += 1;
            }
        }
    }
    n
}

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

#[test]
fn sound_without_ap_draws_the_speaker_and_mic_icons() {
    let bytes = page(
        &["4 0 R", "5 0 R"],
        vec![
            obj("<< /Type /Annot /Subtype /Sound /Rect [20 130 70 180] /F 0 /Name (Speaker) /Sound 6 0 R >>"),
            obj("<< /Type /Annot /Subtype /Sound /Rect [120 130 170 180] /F 0 /Name (Mic) /Sound 6 0 R >>"),
            stream("/R 8000 /C 1 /B 8", &[0u8; 8]),
        ],
    );
    let b = render(&bytes);
    // Each icon sits at its annotation's top left: 20 x 20 points, y up.
    assert!(ink(&b, 20, 20, 45, 45) > 20, "the Speaker icon draws");
    assert!(ink(&b, 120, 20, 145, 45) > 20, "the Mic icon draws");
}

#[test]
fn movie_without_ap_draws_its_poster_image() {
    let bytes = page(
        &["4 0 R"],
        vec![
            obj("<< /Type /Annot /Subtype /Movie /Rect [50 50 150 150] /F 0 /Movie << /F (clip.mp4) /Poster 5 0 R >> >>"),
            image(0, 128, 0),
        ],
    );
    let b = render(&bytes);
    assert_eq!(px(&b, 100, 100), [0, 128, 0], "the poster fills the annotation");
    assert_eq!(px(&b, 20, 20), [255, 255, 255], "nothing outside it");
}

#[test]
fn image_xobject_attached_as_ap_n_draws() {
    let bytes = page(
        &["4 0 R"],
        vec![
            obj("<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /F 0 /AP << /N 5 0 R >> >>"),
            image(0, 0, 200),
        ],
    );
    let b = render(&bytes);
    assert_eq!(px(&b, 100, 100), [0, 0, 200], "the image fills the rect");
    assert_eq!(px(&b, 20, 20), [255, 255, 255]);
}

#[test]
fn a_zero_width_appearance_box_draws_nothing_and_doesnt_panic() {
    let bytes = page(
        &["4 0 R"],
        vec![
            obj("<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /F 0 /AP << /N 5 0 R >> >>"),
            stream("/Type /XObject /Subtype /Form /BBox [0 0 0 40]", b"0 g 0 0 100 100 re f"),
        ],
    );
    let b = render(&bytes);
    assert_eq!(ink(&b, 0, 0, 200, 200), 0, "a degenerate box draws nothing");
}

#[test]
fn screen_without_ap_draws_nothing() {
    let bytes = page(
        &["4 0 R"],
        vec![obj("<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /F 0 /A << /S /Rendition >> >>")],
    );
    let b = render(&bytes);
    assert_eq!(ink(&b, 0, 0, 200, 200), 0, "no /AP, no default appearance");
}
