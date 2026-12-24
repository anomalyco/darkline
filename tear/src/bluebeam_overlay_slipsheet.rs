//! Comparing revised pages over old ones: a blended overlay keeps shared ink neutral, marks
//! old-only ink red and new-only ink blue on light and dark paper, paper stays paper, and an
//! alignment offset brings a shifted feature back onto itself. Slip-sheeting matches revised
//! pages to a labeled base by label or index, carries every annotation, measurement, link and
//! page scale across revised page geometry, survives a save and reload, and takes back the whole
//! change with one undo.
//!
//! --plant-bug makes slip-sheeting drop the preserved annotations. By --bug-name,
//! `overlay-shared-ink-tinted`: shared ink in the overlay drifts toward a hue;
//! `slipsheet-undo-broken`: undo leaves the revised pages in place.

use crate::common;
use reader_core::Bitmap;
use reader_core::Transform;
use reader_core::compare::overlay::{OverlayOptions, align_offset_from_points, composite_overlay};
use reader_core::measure::{MeasureData, MeasureKind, Scale};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::links::{self, DestFit, LinkSpec, LinkTarget};
use reader_ops::edit::measure;
use reader_ops::edit::slipsheet::{self, MatchMode, plan_slipsheet};
use reader_ops::edit::{self, EditDoc, Op, PageGeom, SaveMode, SaveOptions};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, expect_eq};

/// Planted in this host: slip-sheeting copies the revised pages without their annotations.
const BUG: &str = "slipsheet-drops-annotations";
/// Planted in this host: shared ink in the overlay is tinted instead of staying neutral.
const BUG_OVERLAY: &str = "overlay-shared-ink-tinted";
/// Planted in this host: undo does not take the slip-sheet back.
const BUG_UNDO: &str = "slipsheet-undo-broken";
const HOST: &str = "overlay-slipsheet";
const DATE: &str = "D:20261224000000Z";
/// The light palette's shared ink is charcoal (27, 29, 32): its widest channel gap is 5. A tinted
/// bug moves it by tens.
const NEUTRAL_SPREAD: i32 = 5;

fn ensure(name: &str, ok: bool, message: impl Into<String>) -> Result<(), Failure> {
    if ok {
        Ok(())
    } else {
        Err(Failure::assert(name, message))
    }
}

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

fn tint_shared_ink(out: &mut Bitmap, dark: bool) {
    for px in out.data.as_chunks_mut::<4>().0 {
        let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
        let gap = spread([px[0], px[1], px[2]]);
        let sum = r + g + b;
        let shared = gap <= NEUTRAL_SPREAD && if dark { sum > 600 } else { sum < 200 };
        if shared {
            px[0] = (r + 30).clamp(0, 255) as u8;
            px[1] = g.clamp(0, 255) as u8;
            px[2] = (b - 30).clamp(0, 255) as u8;
        }
    }
}

fn composite_for_test(a: Option<&Bitmap>, b: Option<&Bitmap>, scale: f32, opts: &OverlayOptions, bug_overlay: bool) -> Bitmap {
    let mut out = composite_overlay(a, b, scale, opts);
    if bug_overlay {
        tint_shared_ink(&mut out, opts.dark);
    }
    out
}

fn check_overlay(bug_overlay: bool) -> Result<(), Failure> {
    for dark in [false, true] {
        // Shared ink in the top-left, old-only ink below it, new-only ink to the right, bare paper
        // in the bottom-right.
        let a = ink_canvas(40, 40, &[(4, 4, 16, 16), (4, 24, 16, 36)]);
        let b = ink_canvas(40, 40, &[(4, 4, 16, 16), (24, 4, 36, 16)]);
        let opts = OverlayOptions { dark, ..Default::default() };
        let out = composite_for_test(Some(&a), Some(&b), 1.0, &opts, bug_overlay);
        let shared = pixel(&out, 10, 10);
        ensure(
            "overlay-shared-ink-neutral",
            spread(shared) <= NEUTRAL_SPREAD,
            format!("dark={dark}: shared ink {shared:?} spread {}", spread(shared)),
        )?;
        let sum = i32::from(shared[0]) + i32::from(shared[1]) + i32::from(shared[2]);
        ensure(
            "overlay-shared-ink-charcoal",
            if dark { sum > 600 } else { sum < 300 },
            format!("dark={dark}: shared ink {shared:?} lum {sum}"),
        )?;
        let old_only = pixel(&out, 10, 30);
        ensure(
            "overlay-old-ink-red",
            i32::from(old_only[0]) > i32::from(old_only[2]) + 20,
            format!("dark={dark}: old-only ink {old_only:?}"),
        )?;
        let new_only = pixel(&out, 30, 10);
        ensure(
            "overlay-new-ink-blue",
            i32::from(new_only[2]) > i32::from(new_only[0]) + 20,
            format!("dark={dark}: new-only ink {new_only:?}"),
        )?;
        let paper = pixel(&out, 30, 30);
        let want = if dark { [24u8, 24, 26] } else { [255u8, 255, 255] };
        ensure("overlay-paper", paper == want, format!("dark={dark}: paper {paper:?} != {want:?}"))?;
    }

    // The new page's feature sits 3 points right and 2 points up of the old one. At scale 2 that
    // is +6 and -4 pixels: the offset from the two matching points brings them back together.
    let a = ink_canvas(40, 40, &[(6, 6, 14, 14)]);
    let b = ink_canvas(40, 40, &[(12, 2, 20, 10)]);
    let offset = align_offset_from_points([10.0, 10.0], [13.0, 8.0]);
    ensure(
        "overlay-align-offset",
        (offset.0 + 3.0).abs() < 1e-5 && (offset.1 - 2.0).abs() < 1e-5,
        format!("offset {offset:?}"),
    )?;
    for dark in [false, true] {
        let opts = OverlayOptions { dark, offset_x_pt: offset.0, offset_y_pt: offset.1, ..Default::default() };
        let out = composite_for_test(Some(&a), Some(&b), 2.0, &opts, bug_overlay);
        let aligned = pixel(&out, 10, 10);
        ensure(
            "overlay-aligned-neutral",
            spread(aligned) <= NEUTRAL_SPREAD,
            format!("dark={dark}: aligned point {aligned:?} spread {}", spread(aligned)),
        )?;
        let raw = composite_for_test(Some(&a), Some(&b), 2.0, &OverlayOptions { dark, ..Default::default() }, bug_overlay);
        let shifted = pixel(&raw, 10, 10);
        ensure(
            "overlay-before-align-red",
            i32::from(shifted[0]) > i32::from(shifted[2]) + 20,
            format!("dark={dark}: unaligned point {shifted:?}"),
        )?;
    }
    Ok(())
}

// ---- Fixtures ----------------------------------------------------------------------------------

fn pages_pdf(sizes: &[(f64, f64)], rotations: &[i32], labels: Option<&str>) -> Vec<u8> {
    let label_obj = if labels.is_some() { Some(sizes.len() + 3) } else { None };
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
    common::pdf(&objs)
}

fn open_bytes(bytes: Vec<u8>) -> Result<EditDoc, Failure> {
    edit::open(std::sync::Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("open", e.to_string()))
}

fn save_bytes(doc: &EditDoc) -> Result<Vec<u8>, Failure> {
    doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() })
        .map_err(|e| Failure::assert("save", e.to_string()))
}

fn add_markup(doc: &mut EditDoc, page: usize, markup: Markup, id: &str) -> Result<(), Failure> {
    doc.apply(Op::AddMarkup { page, markup, id: id.into(), date: DATE.into() })
        .map(|_| ())
        .map_err(|e| Failure::assert("base-markup", e.to_string()))
}

fn add_link(doc: &mut EditDoc, page: usize, rect: [f64; 4], target: LinkTarget) -> Result<(), Failure> {
    doc.apply(Op::AddLink { page, spec: LinkSpec::new(rect, target) })
        .map(|_| ())
        .map_err(|e| Failure::assert("base-link", e.to_string()))
}

/// The base: three pages labeled A-101 to A-103, each with markup annotations, a measurement and
/// a link, and a 1:100 page scale viewport.
fn base_pdf() -> Result<Vec<u8>, Failure> {
    let raw = pages_pdf(&[(400.0, 300.0); 3], &[0, 0, 0], Some("0 << /S /D /P (A-) /St 101 >>"));
    let mut doc = open_bytes(raw)?;
    let scale = Scale::parse_ratio("1:100").ok_or_else(|| Failure::assert("scale", "1:100 should parse"))?;
    doc.apply(Op::SetPageScale { pages: vec![0, 1, 2], scale: Some(scale.clone()), date: DATE.into() })
        .map_err(|e| Failure::assert("base-scale", e.to_string()))?;

    let length_md = |label: &str| MeasureData {
        kind: MeasureKind::Length,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: None,
        label: Some(label.into()),
        count_index: None,
    };
    let area_md = MeasureData {
        kind: MeasureKind::Area,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: None,
        label: Some("Room".into()),
        count_index: None,
    };

    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::Highlight(vec![[20.0, 20.0, 140.0, 40.0]]),
            color: [1.0, 0.9, 0.2],
            opacity: 0.4,
            width: 1.0,
            contents: Some("Base highlight one".into()),
            ..Markup::default()
        },
        "base-h1",
    )?;
    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::Line {
                from: [40.0, 90.0],
                to: [160.0, 90.0],
                start_end: LineEnding::None,
                end_end: LineEnding::None,
            },
            color: [0.1, 0.2, 0.6],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Wall".into()),
            measure: Some(length_md("Wall")),
            ..Markup::default()
        },
        "base-m1",
    )?;
    add_link(&mut doc, 0, [180.0, 180.0, 240.0, 200.0], LinkTarget::GoTo { page: 1, fit: DestFit::Fit })?;

    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Square([40.0, 60.0, 140.0, 120.0]),
            color: [0.1, 0.5, 0.3],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Base box two".into()),
            ..Markup::default()
        },
        "base-b2",
    )?;
    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Square([40.0, 60.0, 140.0, 120.0]),
            color: [0.3, 0.2, 0.7],
            opacity: 1.0,
            width: 1.0,
            contents: Some("Room".into()),
            measure: Some(area_md),
            ..Markup::default()
        },
        "base-m2",
    )?;
    add_link(&mut doc, 1, [180.0, 180.0, 260.0, 200.0], LinkTarget::Uri("https://example.invalid/base".into()))?;

    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Highlight(vec![[30.0, 30.0, 130.0, 50.0]]),
            color: [1.0, 0.7, 0.2],
            opacity: 0.4,
            width: 1.0,
            contents: Some("Base highlight three".into()),
            ..Markup::default()
        },
        "base-h3",
    )?;
    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Line {
                from: [60.0, 80.0],
                to: [200.0, 80.0],
                start_end: LineEnding::None,
                end_end: LineEnding::None,
            },
            color: [0.6, 0.2, 0.1],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Beam".into()),
            measure: Some(length_md("Beam")),
            ..Markup::default()
        },
        "base-m3",
    )?;
    add_link(&mut doc, 2, [200.0, 200.0, 260.0, 220.0], LinkTarget::GoTo { page: 0, fit: DestFit::Fit })?;

    save_bytes(&doc)
}

/// Revised pages in a different order: a-102 is the rotated, resized page (displayed 360 x 420),
/// a-101 is resized, a-103 keeps its size, and a-104 is extra.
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

/// Revised pages whose labels match none of the base's, so only index matching finds them.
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

// ---- Document facts ---------------------------------------------------------------------------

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

fn facts(doc: &EditDoc) -> Result<Facts, Failure> {
    let mut pages = Vec::with_capacity(doc.page_count());
    for page in 0..doc.page_count() {
        let pr = doc.page(page).map_err(|e| Failure::assert("page", e.to_string()))?;
        let geom = PageGeom::of(doc, pr);
        let (w, h) = geom.size();
        let page_scale = measure::page_scale(doc, page);
        let mut annots_out = Vec::new();
        for pa in annots::list(doc, page).map_err(|e| Failure::assert("annots", e.to_string()))? {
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
            .map_err(|e| Failure::assert("links", e.to_string()))?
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
    Ok(Facts { pages, labels: slipsheet::page_labels_from_doc(doc) })
}

fn apply_slip(
    doc: &mut EditDoc,
    revised: &[u8],
    mappings: &[(usize, usize)],
    append_unmatched: bool,
    drop_annotations: bool,
) -> Result<(), Failure> {
    let index = u16::try_from(doc.source_count()).map_err(|_| Failure::assert("source-index", "too many sources"))?;
    let src = edit::source(std::sync::Arc::new(Bytes::Owned(revised.to_vec())), None, None, index)
        .map_err(|e| Failure::assert("slip-source", e.to_string()))?;
    let source = doc.add_source(std::sync::Arc::new(src));
    doc.apply(Op::SlipSheet { source, mappings: mappings.to_vec(), append_unmatched, id: "slip-1".into(), date: DATE.into() })
        .map_err(|e| Failure::assert("slip-apply", e.to_string()))?;
    if drop_annotations {
        let mut items = Vec::new();
        for page in 0..doc.page_count() {
            for pa in annots::list(doc, page).map_err(|e| Failure::assert("slip-list", e.to_string()))? {
                items.push((page, pa.annot));
            }
        }
        annots::delete(doc, &items).map_err(|e| Failure::assert("slip-drop", e.to_string()))?;
    }
    Ok(())
}

fn check_preserved(base: &Facts, got: &Facts, pages: usize) -> Result<(), Failure> {
    ensure(
        "slip-page-count",
        got.pages.len() == pages,
        format!("expected {pages} pages, got {}", got.pages.len()),
    )?;
    for (i, (g, w)) in got.pages.iter().zip(base.pages.iter()).enumerate() {
        ensure("slip-annots-preserved", g.annots == w.annots, format!("page {i}: {:?} != {:?}", g.annots, w.annots))?;
        ensure("slip-links-preserved", g.links == w.links, format!("page {i}: {:?} != {:?}", g.links, w.links))?;
        ensure(
            "slip-scale-preserved",
            g.scale == w.scale && g.scale.is_some(),
            format!("page {i}: {:?} != {:?}", g.scale, w.scale),
        )?;
        for a in &g.annots {
            let inside = a.rect[0] >= 0
                && a.rect[1] >= 0
                && a.rect[2] <= g.size[0] + 10
                && a.rect[3] <= g.size[1] + 10;
            ensure(
                "slip-annot-in-bounds",
                inside,
                format!("page {i}: annotation {:?} outside displayed size {:?}", a.rect, g.size),
            )?;
        }
    }
    Ok(())
}

fn check_geometry(got: &Facts, expected: &[([i64; 2], i32)]) -> Result<(), Failure> {
    ensure(
        "slip-geometry-count",
        got.pages.len() == expected.len(),
        format!("expected {} pages, got {}", expected.len(), got.pages.len()),
    )?;
    for (i, (page, &(size, rot))) in got.pages.iter().zip(expected).enumerate() {
        ensure(
            "slip-page-geometry",
            page.size == size && page.rot == rot,
            format!("page {i}: size {:?} rot {} != {size:?} rot {rot}", page.size, page.rot),
        )?;
    }
    Ok(())
}

fn check_plan_label(app: &App) -> Result<(), Failure> {
    let base = open_bytes(app.base.clone())?;
    ensure(
        "base-labels",
        slipsheet::page_labels_from_doc(&base) == vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string()],
        format!("base labels {:?}", slipsheet::page_labels_from_doc(&base)),
    )?;
    let plan = plan_slipsheet(&base, std::sync::Arc::new(Bytes::Owned(app.rev_label.clone())), MatchMode::Label)
        .map_err(|e| Failure::assert("plan-label", e.to_string()))?;
    ensure("plan-label-rows", plan.rows.len() == 3, format!("rows {}", plan.rows.len()))?;
    let got: Vec<(String, Option<usize>, Option<String>, usize, bool)> = plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want = vec![
        ("A-101".to_string(), Some(1), Some("a-101".to_string()), 3, true),
        ("A-102".to_string(), Some(0), Some("a-102".to_string()), 3, true),
        ("A-103".to_string(), Some(2), Some("a-103".to_string()), 3, false),
    ];
    ensure("plan-label-rows-map", got == want, format!("label plan {got:?} != {want:?}"))?;
    ensure("plan-label-matched", plan.matched_count == 3, format!("matched {}", plan.matched_count))?;
    ensure("plan-label-kept", plan.total_markups_kept == 9, format!("kept {}", plan.total_markups_kept))?;
    ensure(
        "plan-label-unmatched",
        plan.unmatched_revised == vec![(3, "a-104".to_string())],
        format!("unmatched {:?}", plan.unmatched_revised),
    )?;
    Ok(())
}

fn check_plan_index(app: &App) -> Result<(), Failure> {
    let base = open_bytes(app.base.clone())?;
    let plan = plan_slipsheet(&base, std::sync::Arc::new(Bytes::Owned(app.rev_index.clone())), MatchMode::Index)
        .map_err(|e| Failure::assert("plan-index", e.to_string()))?;
    ensure("index-plan-rows", plan.rows.len() == 3, format!("rows {}", plan.rows.len()))?;
    let got: Vec<(String, Option<usize>, Option<String>, usize, bool)> = plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want = vec![
        ("A-101".to_string(), Some(0), Some("X-201".to_string()), 3, false),
        ("A-102".to_string(), Some(1), Some("X-202".to_string()), 3, true),
        ("A-103".to_string(), Some(2), Some("X-203".to_string()), 3, false),
    ];
    ensure("index-plan-rows-map", got == want, format!("index plan {got:?} != {want:?}"))?;
    ensure("index-plan-matched", plan.matched_count == 3, format!("matched {}", plan.matched_count))?;
    ensure("index-plan-kept", plan.total_markups_kept == 9, format!("kept {}", plan.total_markups_kept))?;
    ensure("index-plan-unmatched", plan.unmatched_revised.is_empty(), format!("unmatched {:?}", plan.unmatched_revised))?;
    Ok(())
}

// ---- Host -------------------------------------------------------------------------------------

pub struct App {
    base: Vec<u8>,
    rev_label: Vec<u8>,
    rev_index: Vec<u8>,
    label_doc: Option<EditDoc>,
    stage: usize,
    drop_annotations: bool,
    overlay_bug: bool,
    undo_bug: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Action {
    CheckOverlay,
    PlanLabel,
    SlipLabel,
    ReloadLabel,
    UndoLabel,
    PlanIndex,
    ApplyIndex,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    stage: usize,
    pages: usize,
    annots: usize,
    links: usize,
}

pub struct OverlaySlipHost;

impl Host for OverlaySlipHost {
    type App = App;
    type Action = Action;
    type Reply = ();
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let bug = ctx.bug.as_deref();
        Ok(App {
            base: base_pdf()?,
            rev_label: revised_label_pdf(),
            rev_index: revised_index_pdf(),
            label_doc: None,
            stage: 0,
            drop_annotations: bug == Some(BUG),
            overlay_bug: bug == Some(BUG_OVERLAY),
            undo_bug: bug == Some(BUG_UNDO),
        })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<(), Failure> {
        match action {
            Action::CheckOverlay => check_overlay(app.overlay_bug)?,
            Action::PlanLabel => check_plan_label(app)?,
            Action::SlipLabel => slip_label(app)?,
            Action::ReloadLabel => reload_label(app)?,
            Action::UndoLabel => undo_label(app)?,
            Action::PlanIndex => check_plan_index(app)?,
            Action::ApplyIndex => apply_index(app)?,
        }
        app.stage += 1;
        Ok(())
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let Some(doc) = app.label_doc.as_ref() else {
            return Some(Ok(Shown { stage: app.stage, pages: 0, annots: 0, links: 0 }));
        };
        let shown = (|| -> Result<Shown, String> {
            let pages = doc.page_count();
            let mut annots = 0usize;
            let mut links = 0usize;
            for page in 0..pages {
                annots += annots::list(doc, page).map_err(|e| e.to_string())?.len();
                links += links::list(doc, page).map_err(|e| e.to_string())?.len();
            }
            Ok(Shown { stage: app.stage, pages, annots, links })
        })();
        Some(shown)
    }
}

fn slip_label(app: &mut App) -> Result<(), Failure> {
    let base_doc = open_bytes(app.base.clone())?;
    let base_facts = facts(&base_doc)?;
    let plan = plan_slipsheet(&base_doc, std::sync::Arc::new(Bytes::Owned(app.rev_label.clone())), MatchMode::Label)
        .map_err(|e| Failure::assert("plan-label", e.to_string()))?;
    let mappings: Vec<(usize, usize)> = plan.rows.iter().filter_map(|r| r.revised_page.map(|j| (r.base_page, j))).collect();
    ensure("slip-mappings", mappings.len() == 3, format!("mappings {mappings:?}"))?;
    let mut doc = open_bytes(app.base.clone())?;
    apply_slip(&mut doc, &app.rev_label, &mappings, true, app.drop_annotations)?;
    let got = facts(&doc)?;
    check_preserved(&base_facts, &got, 4)?;
    check_geometry(
        &got,
        &[
            (size_of(500.0, 350.0), 0),
            (size_of(360.0, 420.0), 90),
            (size_of(400.0, 300.0), 0),
            (size_of(400.0, 300.0), 0),
        ],
    )?;
    let appended = got.pages.get(3).ok_or_else(|| Failure::assert("slip-appended", "no appended page"))?;
    ensure(
        "slip-appended-empty",
        appended.annots.is_empty() && appended.links.is_empty() && appended.scale.is_none(),
        format!("appended page has {:?}", appended),
    )?;
    app.label_doc = Some(doc);
    Ok(())
}

fn reload_label(app: &App) -> Result<(), Failure> {
    let doc = app.label_doc.as_ref().ok_or_else(|| Failure::assert("reload-label", "slip-sheet not applied"))?;
    let live = facts(doc)?;
    let bytes = save_bytes(doc)?;
    let again = open_bytes(bytes)?;
    let loaded = facts(&again)?;
    ensure("slip-save-reload", loaded == live, format!("reloaded {loaded:?} != live {live:?}"))?;
    ensure("slip-reloaded-pages", loaded.pages.len() == 4, format!("pages {}", loaded.pages.len()))?;
    Ok(())
}

fn undo_label(app: &mut App) -> Result<(), Failure> {
    let base = open_bytes(app.base.clone())?;
    let base_facts = facts(&base)?;
    let doc = app.label_doc.as_mut().ok_or_else(|| Failure::assert("undo-label", "slip-sheet not applied"))?;
    if !app.undo_bug {
        doc.undo().map_err(|e| Failure::assert("undo", e.to_string()))?;
        ensure("undo-single-step", !doc.can_undo(), "one undo did not reach the base state")?;
    }
    let got = facts(doc)?;
    ensure("undo-restores-base", got == base_facts, format!("after undo {got:?} != base {base_facts:?}"))?;
    let bytes = save_bytes(doc)?;
    let again = open_bytes(bytes)?;
    let saved = facts(&again)?;
    ensure("undo-saved-base", saved == base_facts, format!("saved undo {saved:?} != base {base_facts:?}"))?;
    Ok(())
}

fn apply_index(app: &App) -> Result<(), Failure> {
    let base_doc = open_bytes(app.base.clone())?;
    let base_facts = facts(&base_doc)?;
    let plan = plan_slipsheet(&base_doc, std::sync::Arc::new(Bytes::Owned(app.rev_index.clone())), MatchMode::Index)
        .map_err(|e| Failure::assert("plan-index", e.to_string()))?;
    let mappings: Vec<(usize, usize)> = plan.rows.iter().filter_map(|r| r.revised_page.map(|j| (r.base_page, j))).collect();
    ensure("index-mappings", mappings.len() == 3, format!("mappings {mappings:?}"))?;
    let mut doc = open_bytes(app.base.clone())?;
    apply_slip(&mut doc, &app.rev_index, &mappings, false, app.drop_annotations)?;
    let got = facts(&doc)?;
    check_preserved(&base_facts, &got, 3)?;
    check_geometry(
        &got,
        &[
            (size_of(400.0, 300.0), 0),
            (size_of(500.0, 400.0), 0),
            (size_of(400.0, 300.0), 0),
        ],
    )?;
    let bytes = save_bytes(&doc)?;
    let again = open_bytes(bytes)?;
    let loaded = facts(&again)?;
    ensure("index-save-reload", loaded == got, format!("reloaded {loaded:?} != live {got:?}"))?;
    Ok(())
}

// ---- Tear test --------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize)]
pub struct StageState {
    pub step: usize,
}

pub struct OverlaySlipTest;

impl Test for OverlaySlipTest {
    type State = StageState;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "bluebeam-overlay-slipsheet".into(),
            description: Some(
                "Overlay blend invariants on light and dark paper with alignment offsets, and slip-sheeting a labeled base onto revised pages by label and index with annotations, measurements, links, page scale, reload and one-step undo".into(),
            ),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, OverlaySlipHost)
    }

    fn state(&self) -> StageState {
        StageState { step: 0 }
    }

    fn choices(&self, w: &World<'_, StageState>) -> Vec<Choice<Action>> {
        let next = match w.state.step {
            0 => Some(Action::CheckOverlay),
            1 => Some(Action::PlanLabel),
            2 => Some(Action::SlipLabel),
            3 => Some(Action::ReloadLabel),
            4 => Some(Action::UndoLabel),
            5 => Some(Action::PlanIndex),
            6 => Some(Action::ApplyIndex),
            _ => None,
        };
        next.into_iter().map(Choice::exact).collect()
    }

    fn act(&self, w: &mut World<'_, StageState>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        w.state.step += 1;
        Ok(())
    }

    fn check(&self, w: &World<'_, StageState>) -> Result<(), Failure> {
        let raw = w.snapshot(HOST).cloned().unwrap_or_default();
        let shown: Result<Shown, String> =
            serde_json::from_value(raw).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let shown = shown.map_err(|e| Failure::assert("observe", e))?;
        let expected: (usize, usize, usize, usize) = match w.state.step {
            0 => (0, 0, 0, 0),
            1 => (1, 0, 0, 0),
            2 => (2, 0, 0, 0),
            3 => (3, 4, 9, 3),
            4 => (4, 4, 9, 3),
            5 => (5, 3, 9, 3),
            6 => (6, 3, 9, 3),
            7 => (7, 3, 9, 3),
            other => (other, 0, 0, 0),
        };
        expect_eq!("stage", shown.stage, expected.0);
        expect_eq!("pages", shown.pages, expected.1);
        expect_eq!("annots", shown.annots, expected.2);
        expect_eq!("links", shown.links, expected.3);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(OverlaySlipTest)]
}
