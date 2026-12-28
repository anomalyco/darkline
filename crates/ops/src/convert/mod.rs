#![forbid(unsafe_code)]
//! Converting any open document to PDF: PDFs as they are, other formats as page images with an
//! invisible text layer, links, outline and metadata carried over.

use crate::edit::links::{self, DestFit, LinkSpec, LinkTarget as EditLinkTarget};
use crate::edit::outline::{self, Entry, Target, View};
use crate::edit::scan::{self, LayerWord};
use crate::edit::{AssembleOptions, EditDoc, Op, Pick};
use crate::pdf::{Data, Dict, Obj, Ref, SaveMode, SaveOptions, StreamObj};
use crate::util::invalid;
use reader_core::{
    Bitmap, CancelToken, Document, Error, LinkTarget as CoreLinkTarget, PageTheme, PaginationState, Quad,
    RenderRequest, Result, Size,
};
use std::collections::HashMap;

/// How a document converts to PDF.
#[derive(Clone, Debug)]
pub struct ConvertOptions {
    /// 0-based page indices to include, in order. `None` converts every page.
    pub pages: Option<Vec<usize>>,
    /// Rasterization resolution (DPI) for generic page rendering (default 150.0, clamped 36.0..=600.0).
    pub dpi: f32,
    /// Optional reflow settings applied before converting a reflowable document.
    pub reflow: Option<reader_core::ReflowOptions>,
    /// Include an invisible searchable text layer (`3 Tr`) when the document has text (default true).
    pub text_layer: bool,
    /// Preserve outline/bookmarks (default true).
    pub outline: bool,
    /// Preserve internal page and URI links (default true).
    pub links: bool,
    /// Preserve document metadata (default true).
    pub metadata: bool,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self { pages: None, dpi: 150.0, reflow: None, text_layer: true, outline: true, links: true, metadata: true }
    }
}

impl ConvertOptions {
    /// Conversion for printing: 200 dpi pages only, without outline or links.
    pub fn for_print(pages: Option<Vec<usize>>) -> Self {
        Self { pages, dpi: 200.0, outline: false, links: false, ..Self::default() }
    }
}

/// What a conversion wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConvertReport {
    pub pages: usize,
    pub bytes: u64,
    pub text_pages: usize,
    pub words: usize,
    pub links: usize,
    pub outline_items: usize,
}

// A page stays within 16M pixels and 8192 a side so one raster never exhausts memory; the render
// caps are the fallback for fitting such a page in one pass.
const MAX_PIXELS: u64 = 16_000_000;
const MAX_SIDE: u32 = 8192;

/// The conversion as an editable document (PDFs losslessly, other formats as rendered pages).
pub fn to_edit_doc(doc: &Document, opts: &ConvertOptions, cancel: &CancelToken) -> Result<(EditDoc, ConvertReport)> {
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    if !opts.dpi.is_finite() || opts.dpi <= 0.0 {
        return Err(invalid("dpi must be positive and finite"));
    }
    if doc.is_pdf() && doc.is_encrypted() {
        return Err(Error::unsupported("cannot convert an encrypted PDF without preserving its encryption; use decrypt or save a copy instead"));
    }
    if !doc.is_pdf() && !doc.capabilities().can_convert_to_pdf() {
        return Err(Error::unsupported("this document format cannot be converted to PDF"));
    }
    let dpi = f64::from(opts.dpi.clamp(36.0, 600.0));

    let reflowed: Option<Document> = if doc.capabilities().is_reflowable() && let Some(mut r) = opts.reflow.clone() {
        r.eager = true;
        Some(doc.reflow(&r, cancel)?)
    } else if matches!(doc.pagination_state(), PaginationState::Provisional { .. }) {
        doc.settle_pagination(cancel)?
    } else {
        None
    };
    let doc = reflowed.as_ref().unwrap_or(doc);

    let count = doc.page_count();
    if count == 0 {
        return Err(invalid("the document has no pages"));
    }
    let selected: Vec<usize> = match &opts.pages {
        None => (0..count).collect(),
        Some(ps) => {
            if ps.is_empty() {
                return Err(invalid("no pages selected"));
            }
            for &p in ps {
                if p >= count {
                    return Err(Error::page(p, count));
                }
            }
            ps.clone()
        }
    };

    if doc.is_pdf() && let Some(pdf) = doc.engine_file() {
        let mut ed = crate::edit::open_engine(pdf, None, doc.path())?;
        if opts.pages.is_some() {
            let picks = selected.iter().map(|&page| Pick { source: 0, page, rotate: 0 }).collect();
            ed.apply(Op::SetPages { picks, options: AssembleOptions::default() })?;
        }
        return Ok((ed, ConvertReport { pages: selected.len(), ..Default::default() }));
    }

    let mut page_map: HashMap<usize, usize> = HashMap::new();
    for (new_idx, &src) in selected.iter().enumerate() {
        page_map.entry(src).or_insert(new_idx);
    }
    let mut sizes: Vec<(Size, f64, f64)> = Vec::with_capacity(selected.len());
    for &src in &selected {
        let size = doc.page_size(src)?;
        let (w, h) = (f64::from(size.w), f64::from(size.h));
        if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
            return Err(invalid(format!("page {} has an invalid size", src + 1)));
        }
        sizes.push((size, w, h));
    }

    let mut ed = crate::edit::images::new_document(selected.len(), |ed, i, parent| {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let (size, w, h) = sizes[i];
        let src = selected[i];
        let scale = render_scale(size, dpi);
        let req = RenderRequest {
            theme: PageTheme::Original,
            background: [255, 255, 255, 255],
            ..RenderRequest::page_f64(src, scale)
        };
        let bitmap = doc.render_complete(&req, cancel)?;
        make_page(ed, parent, w, h, &bitmap)
    })?;

    let mut report = ConvertReport { pages: selected.len(), ..Default::default() };

    if opts.text_layer {
        for (new_idx, &src) in selected.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let tp = doc.text_page_transient(src)?;
            let mut words = Vec::new();
            for word in &tp.words {
                let text = tp.text_range(word.chars.clone());
                if text.trim().is_empty() {
                    continue;
                }
                let quad = Quad::from_rect(word.bbox).points.map(|p| [f64::from(p.x), f64::from(p.y)]);
                words.push(LayerWord { text, quad });
            }
            if !words.is_empty() {
                scan::add_text_layer(&mut ed, new_idx, &words)?;
                report.text_pages += 1;
                report.words += words.len();
            }
        }
    }

    if opts.links {
        for (new_idx, &src) in selected.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            for link in doc.links(src) {
                let target = match link.target {
                    CoreLinkTarget::Uri(uri) => EditLinkTarget::Uri(uri),
                    CoreLinkTarget::Page { page, top } => match page_map.get(&page) {
                        Some(&target_page) => EditLinkTarget::GoTo {
                            page: target_page,
                            fit: DestFit::XYZ { left: None, top: top.filter(|t| t.is_finite()).map(f64::from), zoom: None },
                        },
                        None => continue,
                    },
                    _ => continue,
                };
                let rect = link.rect.map(f64::from);
                if !rect.iter().all(|v| v.is_finite()) || (rect[2] - rect[0]).abs() < 0.01 || (rect[3] - rect[1]).abs() < 0.01 {
                    continue;
                }
                let spec = LinkSpec::new(rect, target);
                links::add(&mut ed, new_idx, &spec)?;
                report.links += 1;
            }
        }
    }

    if opts.outline {
        let entries = outline_entries(&doc.outline(), &page_map);
        report.outline_items = outline::flatten(&entries).len();
        outline::set(&mut ed, &entries)?;
    }

    if opts.metadata {
        let info = doc.info();
        let changes: Vec<(String, Option<String>)> = [
            ("title", info.title),
            ("author", info.author),
            ("subject", info.subject),
            ("keywords", info.keywords),
            ("creator", info.creator),
            ("producer", info.producer),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k.to_string(), Some(v))))
        .collect();
        if !changes.is_empty() {
            ed.apply(Op::SetMetadata { changes, clear: false, strip_xmp: false })?;
        }
    }

    Ok((ed, report))
}

/// Convert `doc` to a PDF file's bytes.
pub fn to_pdf(doc: &Document, opts: &ConvertOptions, cancel: &CancelToken) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    to_pdf_writer(doc, opts, cancel, &mut out)?;
    Ok(out)
}

/// Convert `doc` to a PDF written into `out`, returning what was written.
pub fn to_pdf_writer(doc: &Document, opts: &ConvertOptions, cancel: &CancelToken, out: &mut dyn std::io::Write) -> Result<ConvertReport> {
    let (ed, mut report) = to_edit_doc(doc, opts, cancel)?;
    let saved = ed.save_to(out, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() })?;
    report.bytes = saved.bytes;
    Ok(report)
}

/// The render scale for a page at `dpi`, reduced until the bitmap stays within the pixel caps.
fn render_scale(size: Size, dpi: f64) -> f64 {
    let (w, h) = (f64::from(size.w).max(1e-9), f64::from(size.h).max(1e-9));
    let mut scale = dpi / 72.0;
    scale = scale.min(f64::from(MAX_SIDE) / w.max(h));
    scale = scale.min((MAX_PIXELS as f64 / (w * h)).sqrt());
    loop {
        let (pw, ph) = RenderRequest::full_pixels_f64(size, scale);
        if pw <= MAX_SIDE && ph <= MAX_SIDE && u64::from(pw) * u64::from(ph) <= MAX_PIXELS {
            return scale;
        }
        scale *= 0.98;
        if !scale.is_finite() || scale <= f64::MIN_POSITIVE {
            return scale;
        }
    }
}

/// One page holding `bitmap` scaled to the page's exact point size.
fn make_page(doc: &mut EditDoc, parent: Ref, w: f64, h: f64, bitmap: &Bitmap) -> Result<Ref> {
    let mut page = Dict::new();
    page.set("Type", Obj::name(b"Page"));
    page.set("Parent", parent);
    let media = Obj::Array(vec![Obj::Int(0), Obj::Int(0), Obj::Real(w), Obj::Real(h)]);
    page.set("MediaBox", media.clone());
    page.set("CropBox", media);
    page.set("Rotate", Obj::Int(0));
    let mut resources = Dict::new();
    let contents = match pack_bitmap(bitmap)? {
        None => crate::edit::stamp::new_stream(doc, b""),
        Some((raw, color_space)) => {
            let data = crate::pdf::write::deflate(&raw, 6);
            let mut image = Dict::new();
            image.set("Type", Obj::name(b"XObject"));
            image.set("Subtype", Obj::name(b"Image"));
            image.set("Width", Obj::Int(i64::from(bitmap.width)));
            image.set("Height", Obj::Int(i64::from(bitmap.height)));
            image.set("ColorSpace", Obj::name(color_space));
            image.set("BitsPerComponent", Obj::Int(8));
            image.set("Filter", Obj::name(b"FlateDecode"));
            let image_ref = doc.add(Obj::Stream(Box::new(StreamObj { dict: image, data: Data::Bytes(data.into()) })));
            let mut xobjects = Dict::new();
            xobjects.set("Im0", image_ref);
            resources.set("XObject", Obj::Dict(xobjects));
            let fmt = crate::edit::images::fmt;
            let content = format!("q {} 0 0 {} 0 0 cm /Im0 Do Q\n", fmt(w), fmt(h));
            crate::edit::stamp::new_stream(doc, content.as_bytes())
        }
    };
    page.set("Resources", Obj::Dict(resources));
    page.set("Contents", contents);
    Ok(doc.add(Obj::Dict(page)))
}

/// Pack a straight-alpha RGBA8 bitmap over white: `None` when every pixel is white, else
/// DeviceGray when every pixel is grey and DeviceRGB otherwise.
fn pack_bitmap(bitmap: &Bitmap) -> Result<Option<(Vec<u8>, &'static [u8])>> {
    let bad = || Error::new(reader_core::ErrorKind::Render, "rendered bitmap length does not match its dimensions");
    let n = usize::try_from(u64::from(bitmap.width) * u64::from(bitmap.height)).map_err(|_| bad())?;
    let expected = n.checked_mul(4).ok_or_else(bad)?;
    if bitmap.data.len() != expected {
        return Err(bad());
    }
    if n == 0 {
        return Ok(None);
    }
    let over = |c: &[u8]| -> (u8, u8, u8) {
        let a = u32::from(c[3]);
        if a == 255 {
            return (c[0], c[1], c[2]);
        }
        let mix = |v: u8| ((u32::from(v) * a + 255 * (255 - a) + 127) / 255) as u8;
        (mix(c[0]), mix(c[1]), mix(c[2]))
    };
    let mut all_white = true;
    let mut all_gray = true;
    for c in bitmap.data.as_chunks::<4>().0 {
        let (r, g, b) = over(c);
        if r != 255 || g != 255 || b != 255 {
            all_white = false;
        }
        if r != g || g != b {
            all_gray = false;
        }
        if !all_white && !all_gray {
            break;
        }
    }
    if all_white {
        return Ok(None);
    }
    if all_gray {
        let mut out = Vec::with_capacity(n);
        for c in bitmap.data.as_chunks::<4>().0 {
            out.push(over(c).0);
        }
        return Ok(Some((out, b"DeviceGray")));
    }
    let cap = n.checked_mul(3).ok_or_else(|| Error::new(reader_core::ErrorKind::Render, "rendered bitmap size overflows"))?;
    let mut out = Vec::with_capacity(cap);
    for c in bitmap.data.as_chunks::<4>().0 {
        let (r, g, b) = over(c);
        out.extend_from_slice(&[r, g, b]);
    }
    Ok(Some((out, b"DeviceRGB")))
}

/// Convert an outline tree, remapping pages and dropping entries left without a target.
fn outline_entries(items: &[reader_core::OutlineItem], page_map: &HashMap<usize, usize>) -> Vec<Entry> {
    let mut out = Vec::new();
    for item in items {
        let children = outline_entries(&item.children, page_map);
        let uri = match &item.action {
            Some(CoreLinkTarget::Uri(uri)) => Some(uri.clone()),
            _ => None,
        };
        let excluded_page = item.page.is_some_and(|p| !page_map.contains_key(&p)) && uri.is_none();
        if excluded_page && children.is_empty() {
            continue;
        }
        let target = if let Some(uri) = uri {
            Target::Uri(uri)
        } else if let Some(&page) = item.page.and_then(|p| page_map.get(&p)) {
            Target::Page(View { page, left: None, top: item.top.filter(|t| t.is_finite()).map(f64::from), zoom: None })
        } else {
            Target::None
        };
        out.push(Entry { title: item.title.clone(), target, open: item.open, children, style: Vec::new(), id: None });
    }
    out
}
