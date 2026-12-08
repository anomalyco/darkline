//! Rectangles' fill (`/IC`): an outline-only one writes none and stays hollow; a filled one writes
//! it, draws it in its appearance and reads it back; and another app's filled rectangle keeps its
//! fill when it's moved (it came back hollow, its `/IC` dropped).

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use std::sync::Arc;

/// One 300 x 400 page with another app's rectangle, blue around red (`/IC`), drawn so by its own
/// appearance; page space [41, 61, 139, 159].
fn doc() -> Vec<u8> {
    let ap = "0 0 1 RG 1 0 0 rg 2 w 1 1 98 98 re B";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R] >>".to_string(),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        "<< /Type /Annot /Subtype /Square /Rect [40 240 140 340] /C [0 0 1] /IC [1 0 0] /BS << /W 2 >> /F 4 /P 3 0 R /AP << /N 6 0 R >> >>".to_string(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n{ap}\nendstream", ap.len()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

/// The pixel at page point `p` (top-left origin) of the saved document, drawn at scale 1.
fn pixel(d: &EditDoc, p: [u32; 2]) -> [u8; 3] {
    let doc = Document::from_bytes(d.to_bytes(&SaveOptions::default()).unwrap(), None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let i = ((p[1] * b.width + p[0]) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn red(c: [u8; 3]) -> bool {
    c[0] > 200 && c[1] < 80 && c[2] < 80
}

fn white(c: [u8; 3]) -> bool {
    c.iter().all(|v| *v > 240)
}

/// The rectangle whose left edge is at `x` (page space), and its top at `y`.
fn square_at(d: &EditDoc, x: f64, y: f64) -> annots::PageAnnot {
    let near = |r: &[f64; 4]| (r[0] - x).abs() < 2.0 && (r[1] - y).abs() < 2.0;
    annots::list(d, 0).unwrap().into_iter().find(|a| matches!(a.markup.as_ref().map(|m| &m.shape), Some(Shape::Square(r)) if near(r))).unwrap()
}

#[test]
fn a_rectangle_is_filled_only_with_a_fill_colour() {
    let mut d = open(&doc());
    // Another app's: its fill read.
    assert_eq!(square_at(&d, 41.0, 61.0).markup.unwrap().fill_color, Some([1.0, 0.0, 0.0]));
    let add = |d: &mut EditDoc, rect: [f64; 4], fill_color: Option<[f64; 3]>| {
        let (id, date) = annots::stamp();
        let markup = Markup { shape: Shape::Square(rect), color: [0.0, 0.0, 1.0], width: 2.0, fill_color, ..Markup::default() };
        d.apply(Op::AddMarkup { page: 0, markup, id, date }).unwrap();
    };
    add(&mut d, [160.0, 40.0, 260.0, 140.0], None);
    add(&mut d, [160.0, 200.0, 260.0, 300.0], Some([1.0, 0.0, 0.0]));
    let hollow = square_at(&d, 160.0, 40.0);
    assert!(d.get_dict(hollow.annot).unwrap().get(b"IC").is_none());
    assert_eq!(hollow.markup.unwrap().fill_color, None);
    assert!(white(pixel(&d, [210, 90])), "an outline-only rectangle is filled");
    let filled = square_at(&d, 160.0, 200.0);
    assert!(d.get_dict(filled.annot).unwrap().get(b"IC").is_some());
    let m = filled.markup.unwrap();
    assert_eq!(m.fill_color, Some([1.0, 0.0, 0.0]));
    assert!(red(pixel(&d, [210, 250])), "a filled rectangle isn't filled");
    // Its fill cleared: hollow again, in one edit.
    d.apply(Op::EditMarkup { page: 0, annot: filled.annot, markup: Markup { fill_color: None, ..m }, date: annots::stamp().1 }).unwrap();
    assert!(d.get_dict(filled.annot).unwrap().get(b"IC").is_none());
    assert!(white(pixel(&d, [210, 250])), "a cleared fill still draws");
}

#[test]
fn a_filled_rectangle_moved_stays_filled() {
    let mut d = open(&doc());
    let a = square_at(&d, 41.0, 61.0);
    let m = a.markup.unwrap();
    let shape = m.shape.shifted([0.0, 180.0]).unwrap();
    d.apply(Op::EditMarkup { page: 0, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 }).unwrap();
    assert!(d.get_dict(a.annot).unwrap().get(b"IC").is_some(), "its /IC was dropped");
    assert!(red(pixel(&d, [90, 290])), "moved, it came back hollow");
    assert!(white(pixel(&d, [90, 110])), "it's still drawn where it was");
}