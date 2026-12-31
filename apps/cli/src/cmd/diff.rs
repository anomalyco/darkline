//! `diff` (with `--json`, the change list of [`reader_core::compare`]: text aligned across the
//! whole documents, words, moves, pixels of pages with little text, form values; without it, or
//! with `--schema 1`, the visual diff: changed regions per page and diff images) and `textdiff`
//! (text, line by line across the whole documents, so inserted pages don't shift every later
//! comparison).

use crate::Global;
use crate::input::{Input, parse_pages};
use crate::out::{Fail, line, par_map, print_json, r2, schema};
use clap::Args;
use reader_core::{Bitmap, RenderRequest};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct DiffArgs {
    /// The original PDF.
    pub a: String,
    /// The changed PDF.
    pub b: String,
    /// Pages of A to compare, each with the page at the same position in B's selection.
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Pages of B (default: the same numbers as --pages).
    #[arg(long, value_name = "PAGES")]
    pub pages_b: Option<String>,
    /// Comparison resolution.
    #[arg(long, default_value_t = 96.0)]
    pub dpi: f32,
    /// How different a pixel's colour must be to count (0-255 per channel); rendering is deterministic, so identical pages differ by 0.
    #[arg(long, default_value_t = 16)]
    pub threshold: u8,
    /// Ignore changed areas smaller than this many pixels (specks).
    #[arg(long, default_value_t = 4)]
    pub min_pixels: u32,
    /// Write a diff image per changed page: `{page}` is A's page number. Red: only in A; green: only in B; orange: changed.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    /// JSON shape: 2, the change list (text, pages, graphics, form values); 1, the visual diff per page (--pages, --dpi, --threshold, --min-pixels and -o apply to it).
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=2))]
    pub schema: u8,
    /// Change list: compare text ignoring case.
    #[arg(short, long)]
    pub ignore_case: bool,
    /// Change list: compare letters, digits and spaces only.
    #[arg(long)]
    pub ignore_punctuation: bool,
    /// Change list: don't compare pages with little text by their pixels.
    #[arg(long)]
    pub no_graphics: bool,
    /// Change list: don't compare form values.
    #[arg(long)]
    pub no_forms: bool,
    /// Change list: compare annotations too (by type, place and contents).
    #[arg(long)]
    pub annotations: bool,
    /// Change list: include the matched lines' anchors (each run's first and last line per page), for keeping two views level.
    #[arg(long)]
    pub anchors: bool,
}

#[derive(Serialize, JsonSchema)]
struct Span {
    /// From 1.
    page: usize,
    /// Characters of the page's text layer (`darkline chars`), `[start, end)`, for text.
    #[serde(skip_serializing_if = "Option::is_none")]
    chars: Option<[usize; 2]>,
    /// `[x0, y0, x1, y1]` in points, page space.
    rects: Vec<[f32; 4]>,
}

#[derive(Serialize, JsonSchema)]
struct ChangeSide {
    /// The page it starts on, from 1.
    page: usize,
    /// The words (cut at 2,000 characters), the field's value, the annotation's contents, the page's size.
    #[serde(skip_serializing_if = "String::is_empty")]
    text: String,
    spans: Vec<Span>,
}

#[derive(Serialize, JsonSchema)]
struct ChangeItem {
    /// `insert` (only in B), `delete` (only in A), `change`, `move`.
    kind: &'static str,
    /// `text`, `page` (a whole page, or its size), `graphic` (pixels of a page with little text), `form` (a field's value), `annotation`.
    on: &'static str,
    /// The page of B where it shows (for a deletion, where the deleted content was), from 1.
    page: usize,
    /// The form field's full name, the annotation's type, or `page size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    a: Option<ChangeSide>,
    #[serde(skip_serializing_if = "Option::is_none")]
    b: Option<ChangeSide>,
}

#[derive(Serialize, JsonSchema)]
struct PagePair {
    /// From 1; absent: the page is only in the other document.
    #[serde(skip_serializing_if = "Option::is_none")]
    a: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    b: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct Summary {
    inserts: usize,
    deletes: usize,
    changes: usize,
    moves: usize,
    text: usize,
    pages: usize,
    graphics: usize,
    forms: usize,
    annotations: usize,
}

#[derive(Serialize, JsonSchema)]
struct LineCounts {
    a: usize,
    b: usize,
    matched: usize,
}

/// `reader.diff/2`
#[derive(Serialize, JsonSchema)]
pub struct ChangesDoc {
    schema: String,
    a: String,
    b: String,
    page_count_a: usize,
    page_count_b: usize,
    identical: bool,
    summary: Summary,
    /// Lines with text, and how many the alignment matched.
    lines: LineCounts,
    /// Every page of both documents once, side by side, in order on both.
    pages: Vec<PagePair>,
    /// With --anchors: `[[page_a, y_a], [page_b, y_b]]` (pages from 1, the line's top in points), in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    anchors: Option<Vec<[(usize, f32); 2]>>,
    /// In order of B's pages.
    changes: Vec<ChangeItem>,
}

fn changes(a: &DiffArgs, g: &Global, ia: &Input, ib: &Input) -> Result<(), Fail> {
    use reader_core::compare;
    if a.output.is_some() {
        return Err(Fail::usage("-o writes the visual diff's images: add --schema 1"));
    }
    let (da, db) = (ia.doc()?, ib.doc()?);
    let data = |i: &Input| -> Result<compare::Data, Fail> { Ok(if a.no_forms && !a.annotations { compare::Data::default() } else { i.inspector()?.compare_data(a.annotations) }) };
    let o = compare::Options { ignore_case: a.ignore_case, ignore_punctuation: a.ignore_punctuation, graphics: !a.no_graphics, forms: !a.no_forms, annotations: a.annotations, threads: g.threads, view: 0 };
    let d = compare::compare(da, db, &data(ia)?, &data(ib)?, &o, &reader_core::CancelToken::new(), |_| {})?;
    let rect = |r: &reader_core::Rect| [r2(r.x0), r2(r.y0), r2(r.x1), r2(r.y1)];
    let side = |s: &compare::Side| ChangeSide {
        page: s.spans.first().map_or(0, |s| s.page + 1),
        text: s.text.clone(),
        spans: s.spans.iter().map(|s| Span { page: s.page + 1, chars: s.chars, rects: s.rects.iter().map(rect).collect() }).collect(),
    };
    let s = &d.summary;
    let doc = ChangesDoc {
        schema: "reader.diff/2".into(),
        a: a.a.clone(),
        b: a.b.clone(),
        page_count_a: da.page_count(),
        page_count_b: db.page_count(),
        identical: s.identical,
        summary: Summary { inserts: s.inserts, deletes: s.deletes, changes: s.changes, moves: s.moves, text: s.text, pages: s.pages, graphics: s.graphics, forms: s.forms, annotations: s.annotations },
        lines: LineCounts { a: d.alignment.lines_a, b: d.alignment.lines_b, matched: d.alignment.lines_matched },
        pages: d.alignment.pages.iter().map(|p| PagePair { a: p.a.map(|x| x + 1), b: p.b.map(|x| x + 1) }).collect(),
        anchors: a.anchors.then(|| d.alignment.anchors.iter().map(|n| [(n.a.0 + 1, r2(n.a.1)), (n.b.0 + 1, r2(n.b.1))]).collect()),
        changes: d.changes.iter().map(|c| ChangeItem { kind: c.kind.name(), on: c.on.name(), page: c.page + 1, label: c.label.clone(), a: c.a.as_ref().map(side), b: c.b.as_ref().map(side) }).collect(),
    };
    print_json(&doc)?;
    if s.identical { Ok(()) } else { Err(Fail { reported: true, ..Fail::new("different", 1, "") }) }
}

#[derive(Serialize, JsonSchema, Clone)]
struct Region {
    /// `[x0, y0, x1, y1]` in points, page space of A's page.
    bbox: [f32; 4],
    /// Changed pixels in it at --dpi.
    pixels: u32,
}

#[derive(Serialize, JsonSchema)]
struct PageDiff {
    #[serde(skip_serializing_if = "Option::is_none")]
    page_a: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_b: Option<usize>,
    changed: bool,
    changed_pixels: u64,
    /// Fraction of the page's pixels that changed.
    changed_ratio: f32,
    /// The pages differ in size (points).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    size_differs: bool,
    regions: Vec<Region>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
}

/// `reader.diff/1`
#[derive(Serialize, JsonSchema)]
pub struct DiffDoc {
    schema: String,
    a: String,
    b: String,
    page_count_a: usize,
    page_count_b: usize,
    identical: bool,
    dpi: f32,
    pages: Vec<PageDiff>,
}

fn px(bm: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    if x >= bm.width || y >= bm.height {
        return [255, 255, 255];
    }
    let i = ((y * bm.width + x) * 4) as usize;
    [bm.data[i], bm.data[i + 1], bm.data[i + 2]]
}

/// A diff image: width, height, RGBA.
type DiffImage = (u32, u32, Vec<u8>);

/// Changed regions: pixels differing by more than `threshold` in any channel, gathered on
/// core's 8-pixel grid (`reader_core::compare::visual::regions`).
fn compare(a: &Bitmap, b: &Bitmap, threshold: u8, min_pixels: u32, scale: f32, image: bool) -> (u64, Vec<Region>, Option<DiffImage>) {
    let (w, h) = (a.width.max(b.width), a.height.max(b.height));
    let differs = |x, y| {
        let (pa, pb) = (px(a, x, y), px(b, x, y));
        (0..3).map(|i| pa[i].abs_diff(pb[i])).max().unwrap_or(0) > threshold
    };
    let (total, found) = reader_core::compare::visual::regions(w, h, min_pixels, differs);
    let k = 1.0 / scale;
    let regions: Vec<Region> = found.iter().map(|r| Region { bbox: [r2(r.x0 as f32 * k), r2(r.y0 as f32 * k), r2(r.x1 as f32 * k), r2(r.y1 as f32 * k)], pixels: r.pixels }).collect();
    let mut img = image.then(|| vec![0u8; (w * h * 4) as usize]);
    for y in 0..h {
        for x in 0..w {
            let (pa, pb) = (px(a, x, y), px(b, x, y));
            let changed = differs(x, y);
            if let Some(img) = img.as_mut() {
                let i = ((y * w + x) * 4) as usize;
                let la = (pa[0] as u32 * 3 + pa[1] as u32 * 6 + pa[2] as u32) / 10;
                let lb = (pb[0] as u32 * 3 + pb[1] as u32 * 6 + pb[2] as u32) / 10;
                let c = if !changed {
                    let g = (255 - (255 - la.min(lb)) * 35 / 100) as u8;
                    [g, g, g]
                } else if la + 40 < lb {
                    [220, 40, 40]
                } else if lb + 40 < la {
                    [30, 170, 60]
                } else {
                    [240, 150, 20]
                };
                img[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    }
    // Region outlines on the image.
    if let Some(img) = img.as_mut() {
        for r in &regions {
            let [x0, y0, x1, y1] = r.bbox.map(|v| (v * scale) as u32);
            for x in x0..x1.min(w) {
                for y in [y0.min(h - 1), y1.saturating_sub(1).min(h - 1)] {
                    let i = ((y * w + x) * 4) as usize;
                    img[i..i + 4].copy_from_slice(&[40, 90, 230, 255]);
                }
            }
            for y in y0..y1.min(h) {
                for x in [x0.min(w - 1), x1.saturating_sub(1).min(w - 1)] {
                    let i = ((y * w + x) * 4) as usize;
                    img[i..i + 4].copy_from_slice(&[40, 90, 230, 255]);
                }
            }
        }
    }
    (total, regions, img.map(|i| (w, h, i)))
}

pub fn run(a: &DiffArgs, g: &Global) -> Result<(), Fail> {
    let ia = Input::open(&a.a, a.password.get()?)?;
    let ib = Input::open(&a.b, a.password.get()?)?;
    if g.json && a.schema == 2 {
        return changes(a, g, &ia, &ib);
    }
    let (da, db) = (ia.doc()?, ib.doc()?);
    let pa = parse_pages(&a.pages, da.page_count(), false).map_err(|e| e.file(&a.a))?;
    let pb: Vec<Option<usize>> = match &a.pages_b {
        Some(s) => parse_pages(s, db.page_count(), false)
            .map_err(|e| e.file(&a.b))?
            .into_iter()
            .map(Some)
            .collect(),
        None if a.pages.trim().is_empty() || a.pages.trim().eq_ignore_ascii_case("all") => (0..db.page_count()).map(Some).collect(),
        None => pa.iter().map(|&p| (p < db.page_count()).then_some(p)).collect(),
    };
    let n = pa.len().max(pb.len());
    let pairs: Vec<(Option<usize>, Option<usize>)> = (0..n).map(|i| (pa.get(i).copied(), pb.get(i).copied().flatten())).collect();
    let scale = a.dpi / 72.0;
    let results = par_map(&pairs, g.threads, |&(x, y)| -> Result<PageDiff, Fail> {
        let render = |d: &reader_core::Document, p: usize| crate::cmd::render::render_page(d, &RenderRequest::page(p, scale), &[], &[], false).map(|r| r.0);
        let (ba, bb) = (x.map(|p| render(da, p)).transpose()?, y.map(|p| render(db, p)).transpose()?);
        let blank = |o: &Bitmap| {
            let mut b = o.clone();
            b.data.fill(255);
            b
        };
        let (ba, bb) = match (ba, bb) {
            (Some(a), Some(b)) => (a, b),
            (Some(a), None) => {
                let b = blank(&a);
                (a, b)
            }
            (None, Some(b)) => (blank(&b), b),
            (None, None) => unreachable!(),
        };
        let size_differs = match (x, y) {
            (Some(x), Some(y)) => {
                let (s1, s2) = (da.page_size(x)?, db.page_size(y)?);
                (s1.w - s2.w).abs() > 0.5 || (s1.h - s2.h).abs() > 0.5
            }
            _ => true,
        };
        let (total, regions, img) = compare(&ba, &bb, a.threshold, a.min_pixels, scale, a.output.is_some());
        let changed = !regions.is_empty() || size_differs;
        let mut image = None;
        if changed
            && let (Some(pattern), Some((w, h, data))) = (&a.output, img)
        {
            let path = pattern.replace("{page}", &x.or(y).map_or(0, |p| p + 1).to_string());
            let mut buf = Vec::new();
            crate::cmd::images::encode_png(w, h, 4, &data, &mut buf)?;
            crate::write::write_file(&path, &buf)?;
            image = Some(path);
        }
        let area = (ba.width.max(bb.width) as u64 * ba.height.max(bb.height) as u64).max(1);
        Ok(PageDiff { page_a: x.map(|p| p + 1), page_b: y.map(|p| p + 1), changed, changed_pixels: total, changed_ratio: ((total as f64 / area as f64) * 10000.0).round() as f32 / 10000.0, size_differs, regions, image })
    });
    let pages: Vec<PageDiff> = results.into_iter().collect::<Result<_, _>>()?;
    let identical = pages.iter().all(|p| !p.changed) && da.page_count() == db.page_count();
    if g.json {
        print_json(&DiffDoc { schema: schema("diff"), a: a.a.clone(), b: a.b.clone(), page_count_a: da.page_count(), page_count_b: db.page_count(), identical, dpi: a.dpi, pages })?;
    } else {
        for p in pages.iter().filter(|p| p.changed) {
            let which = match (p.page_a, p.page_b) {
                (Some(x), Some(y)) if x == y => format!("page {x}"),
                (Some(x), Some(y)) => format!("page {x} / {y}"),
                (Some(x), None) => format!("page {x} (only in A)"),
                (None, Some(y)) => format!("page {y} (only in B)"),
                _ => String::new(),
            };
            line(format!("{which}: {} regions, {:.2}% changed{}", p.regions.len(), p.changed_ratio * 100.0, p.image.as_deref().map(|i| format!(" -> {i}")).unwrap_or_default()))?;
            for r in &p.regions {
                line(format!("  [{:.0} {:.0} {:.0} {:.0}] {} px", r.bbox[0], r.bbox[1], r.bbox[2], r.bbox[3], r.pixels))?;
            }
        }
        if identical {
            crate::out::note("no visual differences");
        }
    }
    if identical { Ok(()) } else { Err(Fail { reported: true, ..Fail::new("different", 1, "") }) }
}

// ---- textdiff ----

#[derive(Args, Debug)]
pub struct TextdiffArgs {
    pub a: String,
    pub b: String,
    /// Pages of A (and of B unless --pages-b).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    #[arg(long, value_name = "PAGES")]
    pub pages_b: Option<String>,
    /// Lines of context around changes in the text output.
    #[arg(long, short = 'C', default_value_t = 2)]
    pub context: usize,
    /// Compare whitespace exactly (by default runs of spaces count as one).
    #[arg(long)]
    pub exact: bool,
    #[arg(long, short = 'i')]
    pub ignore_case: bool,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

#[derive(Serialize, JsonSchema)]
struct Side {
    /// 1-based page and line (in reading order) where the change starts.
    page: usize,
    line: usize,
    lines: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct Change {
    /// `delete` (only in A), `insert` (only in B) or `replace`.
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    a: Option<Side>,
    #[serde(skip_serializing_if = "Option::is_none")]
    b: Option<Side>,
}

/// `reader.textdiff/1`
#[derive(Serialize, JsonSchema)]
pub struct TextdiffDoc {
    schema: String,
    a: String,
    b: String,
    identical: bool,
    lines_a: usize,
    lines_b: usize,
    changes: Vec<Change>,
}

struct Lines {
    text: Vec<String>,
    key: Vec<String>,
    at: Vec<(usize, usize)>,
}

fn lines_of(doc: &reader_core::Document, pages: &[usize], threads: usize, exact: bool, nocase: bool) -> Result<Lines, Fail> {
    let per = par_map(pages, threads, |&p| doc.text_page(p).map_err(Fail::from).map(|tp| (p, tp.lines.iter().map(|l| tp.chars[l.chars.clone()].iter().map(|c| c.c).collect::<String>()).collect::<Vec<_>>())));
    let mut out = Lines { text: vec![], key: vec![], at: vec![] };
    for r in per {
        let (p, ls) = r?;
        for (i, l) in ls.into_iter().enumerate() {
            let mut k = if exact { l.clone() } else { l.split_whitespace().collect::<Vec<_>>().join(" ") };
            if nocase {
                k = k.to_lowercase();
            }
            if !exact && k.is_empty() {
                continue;
            }
            out.key.push(k);
            out.text.push(l);
            out.at.push((p + 1, i + 1));
        }
    }
    Ok(out)
}

pub fn textdiff(a: &TextdiffArgs, g: &Global) -> Result<(), Fail> {
    let ia = Input::open(&a.a, a.password.get()?)?;
    let ib = Input::open(&a.b, a.password.get()?)?;
    let (da, db) = (ia.doc()?, ib.doc()?);
    let pa = parse_pages(&a.pages, da.page_count(), false).map_err(|e| e.file(&a.a))?;
    let pb = match &a.pages_b {
        Some(s) => parse_pages(s, db.page_count(), false).map_err(|e| e.file(&a.b))?,
        None if a.pages.trim().eq_ignore_ascii_case("all") => (0..db.page_count()).collect(),
        None => parse_pages(&a.pages, db.page_count(), false).map_err(|e| e.file(&a.b))?,
    };
    let la = lines_of(da, &pa, g.threads, a.exact, a.ignore_case)?;
    let lb = lines_of(db, &pb, g.threads, a.exact, a.ignore_case)?;
    let ops = similar::capture_diff_slices(similar::Algorithm::Patience, &la.key, &lb.key);
    let side = |l: &Lines, r: std::ops::Range<usize>| (!r.is_empty()).then(|| Side { page: l.at[r.start].0, line: l.at[r.start].1, lines: l.text[r].to_vec() });
    let mut changes = Vec::new();
    for op in &ops {
        match *op {
            similar::DiffOp::Equal { .. } => {}
            similar::DiffOp::Delete { old_index, old_len, .. } => changes.push(Change { op: "delete", a: side(&la, old_index..old_index + old_len), b: None }),
            similar::DiffOp::Insert { new_index, new_len, .. } => changes.push(Change { op: "insert", a: None, b: side(&lb, new_index..new_index + new_len) }),
            similar::DiffOp::Replace { old_index, old_len, new_index, new_len } => changes.push(Change { op: "replace", a: side(&la, old_index..old_index + old_len), b: side(&lb, new_index..new_index + new_len) }),
        }
    }
    let identical = changes.is_empty();
    if g.json {
        print_json(&TextdiffDoc { schema: schema("textdiff"), a: a.a.clone(), b: a.b.clone(), identical, lines_a: la.key.len(), lines_b: lb.key.len(), changes })?;
    } else if !identical {
        line(format!("--- {}\n+++ {}", a.a, a.b))?;
        for group in similar::group_diff_ops(ops, a.context) {
            let (first, last) = (group.first().expect("non-empty"), group.last().expect("non-empty"));
            let (oa, ob) = (first.old_range().start, first.new_range().start);
            let (ea, eb) = (last.old_range().end, last.new_range().end);
            let at = |l: &Lines, i: usize| l.at.get(i).or(l.at.last()).map(|(p, n)| format!("p{p}:{n}")).unwrap_or_else(|| "-".into());
            line(format!("@@ -{} ({} lines) +{} ({} lines) @@", at(&la, oa), ea - oa, at(&lb, ob), eb - ob))?;
            for op in &group {
                for (tag, old, new) in op.iter_slices(&la.text, &lb.text).map(|(t, s)| (t, s, s)) {
                    let _ = new;
                    let mark = match tag {
                        similar::ChangeTag::Equal => ' ',
                        similar::ChangeTag::Delete => '-',
                        similar::ChangeTag::Insert => '+',
                    };
                    for l in old {
                        line(format!("{mark}{l}"))?;
                    }
                }
            }
        }
    } else {
        crate::out::note("no text differences");
    }
    if identical { Ok(()) } else { Err(Fail { reported: true, ..Fail::new("different", 1, "") }) }
}
