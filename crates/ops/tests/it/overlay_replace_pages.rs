//! Overlay blending and replacing pages: shared ink stays neutral on light and dark paper, old ink
//! is red, new ink is blue, white stays paper, alignment offsets bring a shifted feature back,
//! exported overlays reopen and render with a legend strip, replace-pages plans match by label and
//! index, and applying a replace sheet preserves annotations, measurements, page scale and links
//! through save/reopen and one-step undo.

use reader_core::compare::overlay::{OverlayMode, OverlayOptions, align_offset_from_points, composite_overlay};
use reader_core::measure::{MeasureData, MeasureKind, Scale};
use reader_core::{Bitmap, CancelToken, Document, RenderRequest, Transform};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::links::{self, DestFit, LinkSpec, LinkTarget};
use reader_ops::edit::measure;
use reader_ops::edit::overlay::export_overlay_pdf;
use reader_ops::edit::replace_pages::{self, MatchMode, plan_replace_pages};
use reader_ops::pdf::Obj;
use reader_ops::edit::{self, EditDoc, Op, PageGeom, SaveMode, SaveOptions};
use std::sync::Arc;

const DATE: &str = "D:20261224000000Z";
const NEUTRAL_SPREAD: i32 = 5;

// ---- Overlay -----------------------------------------------------------------------------------

fn ink_canvas(w: u32, h: u32, rects: &[(u32, u32, u32, u32)]) -> Bitmap {
    let mut data = vec![255u8; (w as usize) * (h as usize) * 4];
    for &(x0, y0, x1, y1) in rects {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                data[i] = 0;
                data[i + 1] = 0;
                data[i + 2] = 0;
                data[i + 3] = 255;
            }
        }
    }
    Bitmap { width: w, height: h, data, page_to_pixel: Transform::IDENTITY, truncated: false, provisional: false }
}

fn pixel(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn spread(px: [u8; 3]) -> i32 {
    let lo = px.iter().copied().min().unwrap_or(0);
    let hi = px.iter().copied().max().unwrap_or(0);
    i32::from(hi) - i32::from(lo)
}

#[test]
fn composite_overlay_blends_shared_old_new_and_paper_on_light_and_dark() {
    for dark in [false, true] {
        // Shared ink in the top-left, old-only ink below it, new-only ink to the right and bare
        // paper in the bottom-right.
        let a = ink_canvas(40, 40, &[(4, 4, 16, 16), (4, 24, 16, 36)]);
        let b = ink_canvas(40, 40, &[(4, 4, 16, 16), (24, 4, 36, 16)]);
        let opts = OverlayOptions { dark, ..Default::default() };
        let out = composite_overlay(Some(&a), Some(&b), 1.0, &opts);
        let shared = pixel(&out, 10, 10);
        assert!(spread(shared) <= NEUTRAL_SPREAD, "dark={dark}: shared ink {shared:?} spread {}", spread(shared));
        let sum = i32::from(shared[0]) + i32::from(shared[1]) + i32::from(shared[2]);
        assert!(if dark { sum > 600 } else { sum < 300 }, "dark={dark}: shared ink {shared:?} lum {sum}");
        let old_only = pixel(&out, 10, 30);
        assert!(i32::from(old_only[0]) > i32::from(old_only[2]) + 20, "dark={dark}: old-only ink {old_only:?}");
        let new_only = pixel(&out, 30, 10);
        assert!(i32::from(new_only[2]) > i32::from(new_only[0]) + 20, "dark={dark}: new-only ink {new_only:?}");
        let paper = pixel(&out, 30, 30);
        let want = if dark { [24u8, 24, 26] } else { [255u8, 255, 255] };
        assert_eq!(paper, want, "dark={dark}: paper");
    }

    // The new page's feature sits 3 points right and 2 points up of the old one. At scale 2 that
    // is +6 and -4 pixels: the offset from the two matching points brings them back together.
    let a = ink_canvas(40, 40, &[(6, 6, 14, 14)]);
    let b = ink_canvas(40, 40, &[(12, 2, 20, 10)]);
    let offset = align_offset_from_points([10.0, 10.0], [13.0, 8.0]);
    assert!((offset.0 + 3.0).abs() < 1e-5 && (offset.1 - 2.0).abs() < 1e-5, "offset {offset:?}");
    for dark in [false, true] {
        let opts = OverlayOptions { dark, offset_x_pt: offset.0, offset_y_pt: offset.1, ..Default::default() };
        let out = composite_overlay(Some(&a), Some(&b), 2.0, &opts);
        let aligned = pixel(&out, 10, 10);
        assert!(spread(aligned) <= NEUTRAL_SPREAD, "dark={dark}: aligned point {aligned:?} spread {}", spread(aligned));
        let raw = composite_overlay(Some(&a), Some(&b), 2.0, &OverlayOptions { dark, ..Default::default() });
        let shifted = pixel(&raw, 10, 10);
        assert!(i32::from(shifted[0]) > i32::from(shifted[2]) + 20, "dark={dark}: unaligned point {shifted:?}");
    }
}

#[test]
fn composite_overlay_modes_show_only_the_chosen_side() {
    let a = ink_canvas(40, 40, &[(4, 4, 16, 16), (4, 24, 16, 36)]);
    let b = ink_canvas(40, 40, &[(4, 4, 16, 16), (24, 4, 36, 16)]);
    let old = composite_overlay(Some(&a), Some(&b), 1.0, &OverlayOptions { mode: OverlayMode::Old, ..Default::default() });
    let shared_old = pixel(&old, 10, 10);
    assert!(i32::from(shared_old[0]) > i32::from(shared_old[2]) + 20, "old mode shared {shared_old:?}");
    let old_only = pixel(&old, 10, 30);
    assert!(i32::from(old_only[0]) > i32::from(old_only[2]) + 20, "old mode old-only {old_only:?}");
    assert_eq!(pixel(&old, 30, 10), [255, 255, 255], "old mode hides new-only ink");

    let new = composite_overlay(Some(&a), Some(&b), 1.0, &OverlayOptions { mode: OverlayMode::New, ..Default::default() });
    let shared_new = pixel(&new, 10, 10);
    assert!(i32::from(shared_new[2]) > i32::from(shared_new[0]) + 20, "new mode shared {shared_new:?}");
    let new_only = pixel(&new, 30, 10);
    assert!(i32::from(new_only[2]) > i32::from(new_only[0]) + 20, "new mode new-only {new_only:?}");
    assert_eq!(pixel(&new, 10, 30), [255, 255, 255], "new mode hides old-only ink");
}

// ---- PDF fixtures ------------------------------------------------------------------------------

fn pdf(objs: &[String]) -> Vec<u8> {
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

fn color_page_pdf(content: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 150] /Resources << >> /Contents 4 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    pdf(&objs)
}

fn pages_pdf(sizes: &[(f64, f64)], rotations: &[i32], labels: Option<&str>) -> Vec<u8> {
    let label_obj = labels.map(|_| sizes.len() + 3);
    let catalog = match label_obj {
        Some(r) => format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {r} 0 R >>"),
        None => "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
    };
    let kids: Vec<String> = (0..sizes.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    let mut objs = vec![catalog, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), sizes.len())];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let rot = rotations.get(i).copied().unwrap_or(0);
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Rotate {rot} /Resources << >> >>"
        ));
    }
    if let Some(nums) = labels {
        objs.push(format!("<< /Nums [{nums}] >>"));
    }
    pdf(&objs)
}

fn open(bytes: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap()
}

fn save(doc: &EditDoc) -> Vec<u8> {
    doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }).unwrap()
}

// ---- Exported overlay PDF ----------------------------------------------------------------------

#[test]
fn export_overlay_pdf_writes_a_valid_pdf_with_a_legend_strip() {
    let old = Document::from_bytes(color_page_pdf("0 g 20 90 60 40 re f"), None).unwrap();
    let new = Document::from_bytes(color_page_pdf("0 g 120 90 60 40 re f"), None).unwrap();
    let bytes = export_overlay_pdf(&old, &new, 72.0, &OverlayOptions::default(), "old.pdf", "new.pdf").unwrap();
    assert!(bytes.starts_with(b"%PDF-"), "not a PDF");
    let doc = Document::from_bytes(bytes, None).unwrap();
    assert_eq!(doc.page_count(), 1);
    let bmp = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    // 200 x 150 page plus the 18-point legend strip at the bottom.
    assert_eq!((bmp.width, bmp.height), (200, 168));
    let old_px = pixel(&bmp, 50, 40);
    assert!(old_px[0] > old_px[2] + 20, "old-only block is not red: {old_px:?}");
    let new_px = pixel(&bmp, 150, 40);
    assert!(new_px[2] > new_px[0] + 20, "new-only block is not blue: {new_px:?}");
    let paper = pixel(&bmp, 100, 100);
    assert!(paper.iter().all(|&c| c > 250), "paper is not white: {paper:?}");
    let bar = pixel(&bmp, 5, 160);
    assert!(bar.iter().all(|&c| (i32::from(c) - 246).abs() <= 4), "legend bar {bar:?}");
    let swatch = pixel(&bmp, 14, 159);
    assert!(swatch[0] > swatch[2] + 20, "legend old swatch {swatch:?}");
}

// ---- Replace pages fixtures and facts -------------------------------------------------------------

fn base_pdf() -> Vec<u8> {
    let raw = pages_pdf(&[(400.0, 300.0); 3], &[0, 0, 0], Some("0 << /S /D /P (A-) /St 101 >>"));
    let mut doc = open(&raw);
    let scale = Scale::parse_ratio("1:100").unwrap();
    doc.apply(Op::SetPageScale { pages: vec![0, 1, 2], scale: Some(scale.clone()), date: DATE.into() }).unwrap();

    let labels = ["Wall", "Room", "Beam"];
    for (page, label) in labels.iter().enumerate() {
        let md = MeasureData {
            kind: MeasureKind::Length,
            scale: Some(scale.clone()),
            unit: scale.unit,
            depth: None,
            label: Some((*label).into()),
            count_index: None,
        };
        doc.apply(Op::AddMarkup {
            page,
            markup: Markup {
                shape: Shape::Note([250.0, 20.0]),
                color: [1.0, 0.8, 0.1],
                contents: Some(format!("Note {}", page + 1)),
                author: Some("tester".into()),
                ..Markup::default()
            },
            id: format!("base-n{page}"),
            date: DATE.into(),
        })
        .unwrap();
        doc.apply(Op::AddMarkup {
            page,
            markup: Markup {
                shape: Shape::Line {
                    from: [40.0, 90.0],
                    to: [160.0, 90.0],
                    start_end: LineEnding::None,
                    end_end: LineEnding::None,
                },
                color: [0.1, 0.2, 0.6],
                opacity: 1.0,
                width: 1.5,
                contents: Some((*label).into()),
                subject: Some((*label).into()),
                measure: Some(md),
                ..Markup::default()
            },
            id: format!("base-m{page}"),
            date: DATE.into(),
        })
        .unwrap();
        let target = match page {
            0 => LinkTarget::GoTo { page: 1, fit: DestFit::Fit },
            1 => LinkTarget::Uri("https://example.invalid/base".into()),
            _ => LinkTarget::GoTo { page, fit: DestFit::Fit },
        };
        doc.apply(Op::AddLink { page, spec: LinkSpec::new([180.0, 180.0, 240.0, 200.0], target) }).unwrap();
    }
    save(&doc)
}

/// Four revised pages for planning: a-102 is first and rotated/resized, a-101 second and resized,
/// a-103 the same size as its base, and a-104 extra.
fn revised_label_pdf() -> Vec<u8> {
    pages_pdf(
        &[(420.0, 360.0), (500.0, 350.0), (400.0, 300.0), (400.0, 300.0)],
        &[90, 0, 0, 0],
        Some(
            "0 << /P (a-102) >> 1 << /P (a-101) >> \
             2 << /P (a-103) >> 3 << /P (a-104) >>",
        ),
    )
}

/// Revised pages whose labels match none of the base's, for index matching.
fn revised_index_pdf() -> Vec<u8> {
    pages_pdf(
        &[(400.0, 300.0), (500.0, 400.0), (400.0, 300.0)],
        &[0, 0, 0],
        Some(
            "0 << /P (X-201) >> 1 << /P (X-202) >> \
             2 << /P (X-203) >>",
        ),
    )
}

/// The two revised pages for replacing pages: A-101 rotated and resized, A-102 resized.
fn revised_replace_pdf() -> Vec<u8> {
    pages_pdf(
        &[(420.0, 360.0), (500.0, 350.0)],
        &[90, 0],
        Some("0 << /S /D /P (A-) /St 101 >> 1 << /S /D /P (A-) /St 102 >>"),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScaleFact {
    units: i64,
    unit: String,
    ratio: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MeasureFact {
    kind: String,
    label: Option<String>,
    unit: String,
    scale: Option<ScaleFact>,
    value: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AnnotFact {
    subtype: String,
    rect: [i64; 4],
    contents: Option<String>,
    measure: Option<MeasureFact>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LinkFact {
    kind: String,
    page: Option<usize>,
    uri: Option<String>,
    dest: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PageFact {
    size: [i64; 2],
    rot: i32,
    annots: Vec<AnnotFact>,
    links: Vec<LinkFact>,
    scale: Option<ScaleFact>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Facts {
    pages: Vec<PageFact>,
    labels: Vec<String>,
}

fn hundredths(v: f64) -> i64 {
    (v * 100.0).round() as i64
}

fn size_of(w: f64, h: f64) -> [i64; 2] {
    [hundredths(w), hundredths(h)]
}

fn scale_fact(s: &Scale) -> ScaleFact {
    ScaleFact {
        units: (s.units_per_pt * 10_000.0).round() as i64,
        unit: s.unit.as_str().to_string(),
        ratio: s.ratio_label.clone(),
    }
}

fn facts(doc: &EditDoc) -> Facts {
    let mut pages = Vec::with_capacity(doc.page_count());
    for page in 0..doc.page_count() {
        let pr = doc.page(page).unwrap();
        let geom = PageGeom::of(doc, pr);
        let (w, h) = geom.size();
        let page_scale = measure::page_scale(doc, page);
        let mut annots_out = Vec::new();
        for pa in annots::list(doc, page).unwrap() {
            let markup = pa.markup.as_ref();
            let contents = markup.and_then(|m| m.contents.clone());
            let measure_fact = match markup {
                Some(m) => m.measure.as_ref().map(|md| {
                    let computed = measure::compute(&m.shape, md, page_scale.as_ref());
                    MeasureFact {
                        kind: md.kind.as_str().to_string(),
                        label: md.label.clone(),
                        unit: computed.unit.as_str().to_string(),
                        scale: md.scale.as_ref().map(scale_fact),
                        value: computed.length.or(computed.area).map(|v| (v * 1000.0).round() as i64),
                    }
                }),
                None => None,
            };
            let rect = pa.rect.map(hundredths);
            annots_out.push(AnnotFact { subtype: pa.subtype, rect, contents, measure: measure_fact });
        }
        let links_out: Vec<LinkFact> = links::list(doc, page)
            .unwrap()
            .into_iter()
            .map(|l| LinkFact { kind: l.kind, page: l.page, uri: l.uri, dest: l.dest })
            .collect();
        pages.push(PageFact {
            size: [hundredths(w), hundredths(h)],
            rot: geom.rotate,
            annots: annots_out,
            links: links_out,
            scale: page_scale.as_ref().map(scale_fact),
        });
    }
    Facts { pages, labels: replace_pages::page_labels_from_doc(doc) }
}

fn check_preserved(base: &Facts, got: &[PageFact]) {
    assert_eq!(got.len(), base.pages.len(), "page count");
    for (i, (g, w)) in got.iter().zip(base.pages.iter()).enumerate() {
        assert_eq!(g.annots, w.annots, "page {i}: annotations");
        assert_eq!(g.links, w.links, "page {i}: links");
        assert_eq!(g.scale, w.scale, "page {i}: scale");
        assert!(g.scale.is_some(), "page {i}: scale missing");
        for a in &g.annots {
            let inside = a.rect[0] >= 0
                && a.rect[1] >= 0
                && a.rect[2] <= g.size[0] + 10
                && a.rect[3] <= g.size[1] + 10;
            assert!(inside, "page {i}: annotation {:?} outside displayed size {:?}", a.rect, g.size);
        }
    }
}

fn check_geometry(got: &Facts, expected: &[([i64; 2], i32)]) {
    assert_eq!(got.pages.len(), expected.len(), "geometry page count");
    for (i, (page, &(size, rot))) in got.pages.iter().zip(expected).enumerate() {
        assert!(
            page.size == size && page.rot == rot,
            "page {i}: size {:?} rot {} != {size:?} rot {rot}",
            page.size,
            page.rot
        );
    }
}

fn add_source(doc: &mut EditDoc, revised: &[u8]) -> usize {
    let index = u16::try_from(doc.source_count()).unwrap();
    let src = edit::source(Arc::new(Bytes::Owned(revised.to_vec())), None, None, index).unwrap();
    doc.add_source(Arc::new(src))
}

#[test]
fn plan_replace_pages_matches_by_label_and_index() {
    let base = open(&base_pdf());
    assert_eq!(
        replace_pages::page_labels_from_doc(&base),
        vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string()]
    );

    let label_plan = plan_replace_pages(&base, Arc::new(Bytes::Owned(revised_label_pdf())), MatchMode::Label).unwrap();
    assert_eq!(label_plan.rows.len(), 3);
    let got_label: Vec<_> = label_plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want_label = vec![
        ("A-101".to_string(), Some(1), Some("a-101".to_string()), 3, true),
        ("A-102".to_string(), Some(0), Some("a-102".to_string()), 3, true),
        ("A-103".to_string(), Some(2), Some("a-103".to_string()), 3, false),
    ];
    assert_eq!(got_label, want_label);
    assert_eq!(label_plan.matched_count, 3);
    assert_eq!(label_plan.total_markups_kept, 9);
    assert_eq!(label_plan.unmatched_revised, vec![(3, "a-104".to_string())]);

    let index_plan = plan_replace_pages(&base, Arc::new(Bytes::Owned(revised_index_pdf())), MatchMode::Index).unwrap();
    assert_eq!(index_plan.rows.len(), 3);
    let got_index: Vec<_> = index_plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want_index = vec![
        ("A-101".to_string(), Some(0), Some("X-201".to_string()), 3, false),
        ("A-102".to_string(), Some(1), Some("X-202".to_string()), 3, true),
        ("A-103".to_string(), Some(2), Some("X-203".to_string()), 3, false),
    ];
    assert_eq!(got_index, want_index);
    assert_eq!(index_plan.matched_count, 3);
    assert_eq!(index_plan.total_markups_kept, 9);
    assert!(index_plan.unmatched_revised.is_empty());
}

#[test]
fn op_replace_pages_preserves_annotations_scale_and_links_through_save_and_one_undo() {
    let base_bytes = base_pdf();
    let base = open(&base_bytes);
    let base_facts = facts(&base);
    assert_eq!(base_facts.pages.len(), 3);
    assert_eq!(
        base_facts.labels,
        vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string()]
    );
    for (i, page) in base_facts.pages.iter().enumerate() {
        assert_eq!(page.annots.len(), 3, "base page {i} annotations");
        assert_eq!(page.annots.iter().filter(|a| a.subtype == "Text").count(), 1, "base page {i} note");
        assert_eq!(page.annots.iter().filter(|a| a.measure.is_some()).count(), 1, "base page {i} measurement");
        assert_eq!(page.links.len(), 1, "base page {i} link");
        assert!(page.scale.is_some(), "base page {i} scale");
    }

    let revised = revised_replace_pdf();
    let mut doc = open(&base_bytes);
    let source = add_source(&mut doc, &revised);
    let plan = plan_replace_pages(&open(&base_bytes), Arc::new(Bytes::Owned(revised.clone())), MatchMode::Label).unwrap();
    let mappings: Vec<(usize, usize)> =
        plan.rows.iter().filter_map(|r| r.revised_page.map(|j| (r.base_page, j))).collect();
    assert_eq!(mappings, vec![(0, 0), (1, 1)]);
    doc.apply(Op::ReplacePages { source, mappings, append_unmatched: true, id: "ss-test".into(), date: DATE.into() }).unwrap();
    assert!(doc.can_undo());

    let got = facts(&doc);
    assert_eq!(got.pages.len(), 3);
    check_preserved(&base_facts, &got.pages);
    check_geometry(&got, &[(size_of(360.0, 420.0), 90), (size_of(500.0, 350.0), 0), (size_of(400.0, 300.0), 0)]);
    // Every base annotation, measurement, scale and link survived, including the rotated/resized
    // page's geometry.
    let measure_count: usize = got.pages.iter().map(|p| p.annots.iter().filter(|a| a.measure.is_some()).count()).sum();
    let note_count: usize = got.pages.iter().map(|p| p.annots.iter().filter(|a| a.subtype == "Text").count()).sum();
    let link_count: usize = got.pages.iter().map(|p| p.links.len()).sum();
    assert_eq!((measure_count, note_count, link_count), (3, 3, 3));
    assert!(got.pages.iter().all(|p| p.scale.is_some()));

    let saved = save(&doc);
    let reopened = open(&saved);
    let loaded = facts(&reopened);
    assert_eq!(loaded, got);
    assert_eq!(Document::from_bytes(saved, None).unwrap().page_count(), 3);

    doc.undo().unwrap();
    assert!(!doc.can_undo(), "one undo did not return to the base state");
    let undone = facts(&doc);
    assert_eq!(undone, base_facts);
    let saved_base = save(&doc);
    let reopened_base = open(&saved_base);
    assert_eq!(facts(&reopened_base), base_facts);

    // append_unmatched carries an unused revised page onto the end as an empty page.
    let mut append_doc = open(&base_bytes);
    let source = add_source(&mut append_doc, &revised);
    append_doc.apply(Op::ReplacePages { source, mappings: vec![(0, 0)], append_unmatched: true, id: "ss-append".into(), date: DATE.into() }).unwrap();
    let appended = facts(&append_doc);
    assert_eq!(appended.pages.len(), 4);
    check_preserved(&base_facts, &appended.pages[..3]);
    check_geometry(
        &appended,
        &[
            (size_of(360.0, 420.0), 90),
            (size_of(400.0, 300.0), 0),
            (size_of(400.0, 300.0), 0),
            (size_of(500.0, 350.0), 0),
        ],
    );
    let last = &appended.pages[3];
    assert!(last.annots.is_empty() && last.links.is_empty() && last.scale.is_none());
}

#[test]
fn plan_replace_pages_handles_huge_roman_page_label_number() {
    let base_bytes = pages_pdf(&[(400.0, 300.0)], &[0], Some("0 << /S /R /St 9000000000000000000 >>"));
    let base = open(&base_bytes);
    let plan = plan_replace_pages(&base, Arc::new(Bytes::Owned(pages_pdf(&[(400.0, 300.0)], &[0], None))), MatchMode::Label).unwrap();
    assert_eq!(plan.rows.len(), 1);
    assert_eq!(plan.rows[0].base_label, "9000000000000000000");
    assert_eq!(plan.total_markups_kept, 0);
}

#[test]
fn append_unmatched_keeps_revised_label_and_set_pages_clears_fixed_labels() {
    let base_bytes = base_pdf();
    let revised = revised_label_pdf();
    let mut doc = open(&base_bytes);
    let source = add_source(&mut doc, &revised);
    let plan = plan_replace_pages(&open(&base_bytes), Arc::new(Bytes::Owned(revised.clone())), MatchMode::Label).unwrap();
    let mappings: Vec<(usize, usize)> =
        plan.rows.iter().filter_map(|r| r.revised_page.map(|j| (r.base_page, j))).collect();
    assert_eq!(mappings.len(), 3);
    doc.apply(Op::ReplacePages { source, mappings, append_unmatched: true, id: "rp-label".into(), date: DATE.into() }).unwrap();
    let got = facts(&doc);
    assert_eq!(got.pages.len(), 4);
    assert_eq!(
        got.labels,
        vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string(), "a-104".to_string()]
    );
    let saved = save(&doc);
    let reopened = open(&saved);
    assert_eq!(facts(&reopened).labels, got.labels);

    let picks: Vec<_> = reopened.picks().into_iter().rev().collect();
    let mut reordered = reopened;
    reordered.apply(Op::SetPages { picks, options: Default::default() }).unwrap();
    let after_saved = open(&save(&reordered));
    assert_eq!(
        facts(&after_saved).labels,
        vec!["a-104".to_string(), "A-103".to_string(), "A-102".to_string(), "A-101".to_string()]
    );
}

#[test]
fn partial_replace_pages_remaps_links_on_unreplaced_pages_and_undoes() {
    let base_bytes = pages_pdf(&[(400.0, 300.0), (400.0, 300.0), (400.0, 300.0)], &[0, 0, 0], None);
    let mut doc = open(&base_bytes);
    // Unreplaced page 2 links to page 1, which will be replaced.
    doc.apply(Op::AddLink { page: 2, spec: LinkSpec::new([20.0, 20.0, 100.0, 40.0], LinkTarget::GoTo { page: 1, fit: DestFit::Fit }) }).unwrap();
    let before = facts(&doc);

    let revised = pages_pdf(&[(500.0, 400.0)], &[90], None);
    let source = add_source(&mut doc, &revised);
    doc.apply(Op::ReplacePages { source, mappings: vec![(1, 0)], append_unmatched: false, id: "rp-link".into(), date: DATE.into() }).unwrap();

    // links::list reports 1-based target page numbers (0-based page 1 -> Some(2)).
    assert_eq!(before.pages[2].links[0].page, Some(2));
    let after = facts(&doc);
    assert_eq!(after.pages[2].links[0].page, Some(2), "link on unreplaced page 3 must still target page 2");
    let reopened = open(&save(&doc));
    assert_eq!(facts(&reopened).pages[2].links[0].page, Some(2), "remapped link must survive save/reopen");

    doc.undo().unwrap();
    assert_eq!(facts(&doc), before, "undo must restore the original link target on unreplaced page 2");
}

#[test]
fn append_unmatched_unlabeled_pages_keep_decimal_labels_and_reused_source_counts_only_its_pages() {
    let base_bytes = pages_pdf(&[(400.0, 300.0); 2], &[0, 0], None);
    let revised = pages_pdf(&[(400.0, 300.0); 2], &[0, 0], None);
    let mut doc = open(&base_bytes);
    let source = add_source(&mut doc, &revised);
    doc.apply(Op::ReplacePages { source, mappings: vec![], append_unmatched: true, id: "rp-unlabeled".into(), date: DATE.into() }).unwrap();
    assert_eq!(facts(&doc).labels, vec!["1", "2", "3", "4"]);
    let reopened = open(&save(&doc));
    assert_eq!(facts(&reopened).labels, vec!["1", "2", "3", "4"]);

    let mut doc = open(&base_bytes);
    let source = add_source(&mut doc, &revised);
    doc.apply(Op::ReplacePages { source, mappings: vec![(0, 0)], append_unmatched: false, id: "rp-reuse-1".into(), date: DATE.into() }).unwrap();
    assert!(doc.apply(Op::ReplacePages { source, mappings: vec![(0, 2)], append_unmatched: false, id: "rp-reuse-2".into(), date: DATE.into() }).is_err());
    doc.apply(Op::ReplacePages { source, mappings: vec![(1, 1)], append_unmatched: false, id: "rp-reuse-3".into(), date: DATE.into() }).unwrap();
    assert_eq!(doc.page_count(), 2);
}

#[test]
fn replace_pages_keeps_foreign_freetext_appearance_and_transforms_viewport_boxes() {
    let stream = "q Q\n";
    let base = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Rotate 0 /VP [<< /Type /Viewport /Name (Detail) /BBox [10 20 110 120] >> << /Type /Viewport /Name (Page Scale) /BBox [0 0 400 300] /Measure << /Type /Measure /Subtype /RL /R (1:100) /X [<< /C 0.01 /U (m) >>] >> >>] /Annots [4 0 R] >>".to_string(),
        "<< /Type /Annot /Subtype /FreeText /Rect [50 200 250 230] /NM (foreign-1) /DA (/Helv 12 Tf 0 0 0 rg) /AP << /N 5 0 R >> /P 3 0 R >>".to_string(),
        format!("<< /Type /XObject /Subtype /Form /BBox [50 200 250 230] /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ]);
    let revised = pages_pdf(&[(500.0, 300.0)], &[90], None);
    let mut doc = open(&base);
    let old_page = doc.page(0).unwrap();
    let old_pd = doc.get_dict(old_page).unwrap();
    let old_ann = doc.dget(&old_pd, b"Annots").unwrap().as_array().unwrap()[0].as_ref().unwrap();
    let old_ann_dict = doc.get_dict(old_ann).unwrap();
    let old_ap = doc.dget(&old_ann_dict, b"AP").unwrap().as_dict().unwrap().clone();
    let old_stream = old_ap.get(b"N").unwrap().as_ref().unwrap();
    let source = add_source(&mut doc, &revised);
    doc.apply(Op::ReplacePages { source, mappings: vec![(0, 0)], append_unmatched: false, id: "rp-foreign".into(), date: DATE.into() }).unwrap();

    let pr = doc.page(0).unwrap();
    let pd = doc.get_dict(pr).unwrap();
    let vps = doc.dget(&pd, b"VP").unwrap().as_array().unwrap().clone();
    assert_eq!(vps.len(), 2);
    let scale_vp = doc.resolve(&vps[1]).as_dict().unwrap().clone();
    let bbox: Vec<f64> = doc.resolve(scale_vp.get(b"BBox").unwrap()).as_array().unwrap().iter().map(|v| doc.resolve(v).as_f64().unwrap()).collect();
    assert_eq!(bbox.as_slice(), &[0.0, 0.0, 500.0, 300.0]);
    let old_pd_after = doc.get_dict(old_page).unwrap();
    let old_vps = doc.resolve(old_pd_after.get(b"VP").unwrap()).as_array().unwrap().clone();
    let old_detail = doc.resolve(&old_vps[0]).as_dict().unwrap().clone();
    let old_bbox: Vec<f64> = doc.resolve(old_detail.get(b"BBox").unwrap()).as_array().unwrap().iter().map(|v| doc.resolve(v).as_f64().unwrap()).collect();
    assert_eq!(old_bbox.as_slice(), &[10.0, 20.0, 110.0, 120.0], "old page viewport was modified");

    let list = annots::list(&doc, 0).unwrap();
    let page_ann = list.iter().find(|a| a.subtype == "FreeText").expect("copied FreeText");
    assert!(page_ann.markup.is_none(), "foreign FreeText was misclassified as editable");
    let ad = doc.get_dict(page_ann.annot).unwrap();
    let nm = match ad.get(b"NM") {
        Some(Obj::Str(s)) => String::from_utf8_lossy(s).into_owned(),
        _ => String::new(),
    };
    assert!(nm.starts_with("copy-") && !nm.starts_with("reader-"), "NM {nm}");
    let ap = doc.dget(&ad, b"AP").unwrap().as_dict().unwrap().clone();
    let n_ref = ap.get(b"N").unwrap().as_ref().unwrap();
    assert_ne!(n_ref, old_stream);
    let new_dict = doc.get_dict(n_ref).unwrap();
    let matrix: Vec<f64> = new_dict.get(b"Matrix").unwrap().as_array().unwrap().iter().map(|v| doc.resolve(v).as_f64().unwrap()).collect();
    assert_eq!(matrix, vec![0.0, 1.0, -1.0, 0.0, 0.0, 0.0]);
    let old_dict = doc.get_dict(old_stream).unwrap();
    assert!(old_dict.get(b"Matrix").is_none(), "old appearance stream was mutated");

    let reopened = open(&save(&doc));
    let saved_list = annots::list(&reopened, 0).unwrap();
    assert!(saved_list.iter().any(|a| a.subtype == "FreeText" && a.markup.is_none()));
}

#[test]
fn replace_pages_after_set_pages_reorder_keeps_reordered_labels() {
    let base = pages_pdf(
        &[(400.0, 300.0), (400.0, 300.0)],
        &[0, 0],
        Some("0 << /P (A-1) >> 1 << /P (A-2) >>"),
    );
    let mut doc = open(&base);
    let picks: Vec<_> = doc.picks().into_iter().rev().collect();
    doc.apply(Op::SetPages { picks, options: Default::default() }).unwrap();
    assert_eq!(replace_pages::page_labels_from_doc(&doc), vec!["A-2", "A-1"]);

    let revised = pages_pdf(&[(500.0, 400.0)], &[0], None);
    let source = add_source(&mut doc, &revised);
    doc.apply(Op::ReplacePages { source, mappings: vec![(0, 0)], append_unmatched: false, id: "rp-ord".into(), date: DATE.into() }).unwrap();
    let reopened = open(&save(&doc));
    assert_eq!(facts(&reopened).labels, vec!["A-2".to_string(), "A-1".to_string()]);
}
