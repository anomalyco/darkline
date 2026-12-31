use crate::Global;
use crate::input::{Common, Input, parse_pages};
use crate::out::{Fail, line, par_map, print_json, r2, schema};
use clap::Args;
use reader_core::{CancelToken, OutlineItem, PageKind};
use reader_ops::inspect::{AnnotTypeCount, ColorInventory, SizeBreakdown, StandardsReport, Summary};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct InfoArgs {
    #[command(flatten)]
    pub common: Common,
    /// Skip the per-page analysis (text, image-only, graphics), which interprets every page.
    #[arg(long)]
    pub no_analysis: bool,
    /// Skip the structure summary (fonts, images, annotations, fields, attachments, layers, security).
    #[arg(long)]
    pub no_structure: bool,
    /// Include the size breakdown by category (images, fonts, content streams...).
    #[arg(long)]
    pub sizes: bool,
    /// Include the colour space inventory and annotation type counts.
    #[arg(long)]
    pub colors: bool,
    /// Include standards conformance claims and accessibility checks (`reader.standards/1`).
    #[arg(long)]
    pub standards: bool,
}

/// What a page is made of.
#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Has text (visible or an invisible OCR layer).
    Text,
    /// No text, mostly covered by images: a scan (`ocr` reads it).
    ImageOnly,
    /// No text, drawn with vector paths or small images.
    Graphics,
    /// Draws nothing.
    Empty,
}

impl From<PageKind> for Kind {
    fn from(k: PageKind) -> Self {
        match k {
            PageKind::Text => Kind::Text,
            PageKind::ImageOnly => Kind::ImageOnly,
            PageKind::Graphics => Kind::Graphics,
            PageKind::Empty => Kind::Empty,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Page {
    page: usize,
    /// Displayed size in points (after rotation and the crop box).
    width: f32,
    height: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    annotations: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<Kind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chars: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    images: Option<usize>,
    /// Fraction of the page covered by images (0..1).
    #[serde(skip_serializing_if = "Option::is_none")]
    image_coverage: Option<f32>,
    /// `/Tabs`: `row`, `column` or `structure`.
    #[serde(skip_serializing_if = "Option::is_none")]
    tabs: Option<String>,
    /// `/Dur`, seconds: how long the page stays up in a presentation.
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<f32>,
    /// `/Trans`: the effect played on arrival at the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    transition: Option<reader_ops::inspect::TransitionFacts>,
}

#[derive(Serialize, JsonSchema)]
struct Outline {
    title: String,
    page: Option<usize>,
    #[schemars(with = "Vec<serde_json::Value>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children: Vec<Outline>,
}

fn outline(items: &[OutlineItem]) -> Vec<Outline> {
    items.iter().map(|i| Outline { title: i.title.clone(), page: i.page.map(|p| p + 1), children: outline(&i.children) }).collect()
}

/// Document information (the info dictionary).
#[derive(Serialize, JsonSchema)]
struct Meta {
    title: Option<String>,
    author: Option<String>,
    subject: Option<String>,
    keywords: Option<String>,
    creator: Option<String>,
    producer: Option<String>,
    creation_date: Option<String>,
    modification_date: Option<String>,
    /// `"1.7"`, `"2.0"`...
    pdf_version: String,
    encrypted: bool,
}

/// `reader.info/1`
#[derive(Serialize, JsonSchema)]
pub struct Info {
    schema: String,
    file: String,
    engine: &'static str,
    page_count: usize,
    /// The format code for a document that isn't a PDF (absent for PDFs).
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    /// The format's version, when the format has one (absent for PDFs).
    #[serde(skip_serializing_if = "Option::is_none")]
    format_version: Option<String>,
    /// What the document's format can do (absent for PDFs).
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<String>>,
    #[serde(flatten)]
    meta: Meta,
    outline: Vec<Outline>,
    /// Whether reading the file needed repairs (it was damaged; the file is untouched). As far as
    /// this run read it: `repair --check` reads every object.
    repaired: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    repairs: Vec<reader_ops::edit::repair::Fix>,
    /// Structure: counts of fonts, images, annotations, form fields, attachments and layers; security; linearization.
    #[serde(skip_serializing_if = "Option::is_none")]
    structure: Option<Summary>,
    /// Bytes used by each kind of object (with --sizes).
    #[serde(skip_serializing_if = "Option::is_none")]
    size_breakdown: Option<SizeBreakdown>,
    /// Colour spaces, image colour and output intent (with --colors).
    #[serde(skip_serializing_if = "Option::is_none")]
    color_inventory: Option<ColorInventory>,
    /// Annotation counts by subtype (with --colors).
    #[serde(skip_serializing_if = "Option::is_none")]
    annotation_counts: Option<Vec<AnnotTypeCount>>,
    /// Standards conformance claims and accessibility checks, when `--standards` was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    standards: Option<StandardsReport>,
    pages: Vec<Page>,
}

pub fn run(a: &InfoArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input| one(a, g, input))
}

fn one(a: &InfoArgs, g: &Global, input: &Input) -> Result<(), Fail> {
    let base = input.doc()?;
    let settled = crate::input::settle_ref(base)?;
    let doc = settled.as_ref().unwrap_or(base);
    let is_pdf = doc.is_pdf();
    let pages = parse_pages(&a.common.pages, doc.page_count(), false)?;
    let insp = if is_pdf {
        if a.sizes || a.colors {
            Some(input.inspector()?)
        } else if a.no_structure {
            None
        } else {
            input.inspector().ok()
        }
    } else if a.sizes || a.colors {
        // The structure breakdown is a PDF-only report; surfaces its conversion hint.
        Some(input.inspector()?)
    } else {
        None
    };
    // Per-page analysis lays out a chapter on the worker; keep EPUB to a few workers so a long
    // book does not hold many chapter layouts and text pages in memory at once.
    let workers = if !is_pdf && g.threads == 0 { 1 } else { g.threads };
    let rows = par_map(&pages, workers, |&p| -> Result<Page, Fail> {
        let s = doc.page_size(p)?;
        let facts = insp.and_then(|i| i.page_facts(p).ok());
        let mut row = Page {
            page: p + 1,
            width: r2(s.w),
            height: r2(s.h),
            rotation: facts.as_ref().map(|f| f.rotation),
            annotations: facts.as_ref().map(|f| f.annotations),
            kind: None,
            has_text: None,
            chars: None,
            images: None,
            image_coverage: None,
            tabs: facts.as_ref().and_then(|f| f.tabs.clone()),
            duration: facts.as_ref().and_then(|f| f.duration),
            transition: facts.as_ref().and_then(|f| f.transition.clone()),
        };
        if !a.no_analysis {
            let an = doc.analyze(p)?;
            row.kind = Some(an.kind.into());
            row.has_text = Some(an.kind == PageKind::Text);
            row.chars = Some(an.chars);
            row.images = Some(an.images);
            row.image_coverage = Some(r2(an.image_coverage));
        }
        Ok(row)
    })
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let cancel = CancelToken::new();
    let size_breakdown = if a.sizes {
        insp.map(|i| i.size_breakdown(&cancel)).transpose().map_err(Fail::from)?.flatten()
    } else {
        None
    };
    let (color_inventory, annotation_counts) = if a.colors {
        let cinv = insp.map(|i| i.color_inventory(&cancel)).transpose().map_err(Fail::from)?.flatten();
        let counts = insp.map(|i| i.annotation_counts());
        (cinv, counts)
    } else {
        (None, None)
    };
    let standards = if a.standards {
        Some(input.inspector()?.standards(&reader_core::CancelToken::new()).map_err(Fail::from)?.ok_or_else(|| Fail::new("cancelled", 6, "the standards check was cancelled"))?)
    } else {
        None
    };
    let m = doc.info();
    // After the pages were read: repairs found reading them count too.
    let repairs = doc.repairs();
    let info = Info {
        schema: schema("info"),
        file: input.name.clone(),
        engine: doc.engine(),
        page_count: doc.page_count(),
        format: (!is_pdf).then(|| doc.format().code().to_string()),
        format_version: if is_pdf { None } else { doc.format_version() },
        capabilities: (!is_pdf).then(|| doc.capabilities().names().into_iter().map(str::to_string).collect()),
        meta: Meta {
            title: m.title,
            author: m.author,
            subject: m.subject,
            keywords: m.keywords,
            creator: m.creator,
            producer: m.producer,
            creation_date: m.creation_date,
            modification_date: m.modification_date,
            pdf_version: m.pdf_version,
            encrypted: m.encrypted,
        },
        outline: outline(&doc.outline()),
        repaired: !repairs.is_empty(),
        repairs: reader_ops::edit::repair::fixes(&repairs),
        structure: insp.map(|i| i.summary()),
        size_breakdown,
        color_inventory,
        annotation_counts,
        standards,
        pages: rows,
    };
    if g.json {
        return print_json(&info);
    }
    line(format!("file:      {}", info.file))?;
    line(format!("pages:     {}", info.page_count))?;
    if is_pdf {
        line(format!("version:   PDF {}{}", info.meta.pdf_version, if info.meta.encrypted { " (encrypted)" } else { "" }))?;
    } else {
        let name = reader_core::FormatRegistry::global().display_name(doc.format());
        let version = info.format_version.as_deref().map(|v| format!(" [{v}]")).unwrap_or_default();
        line(format!("format:    {name}{version}"))?;
    }
    for (k, v) in [("title", &info.meta.title), ("author", &info.meta.author), ("creator", &info.meta.creator), ("producer", &info.meta.producer)] {
        if let Some(v) = v {
            line(format!("{:<10} {v}", format!("{k}:")))?;
        }
    }
    if !info.outline.is_empty() {
        line(format!("outline:   {} top-level entries", info.outline.len()))?;
    }
    for f in &info.repairs {
        line(format!("repaired:  {}", f.description))?;
    }
    if let Some(s) = &info.structure {
        line(format!("size:      {} bytes, {} objects{}{}", s.file_size, s.objects, if s.linearized { ", linearized" } else { "" }, if s.tagged { ", tagged" } else { "" }))?;
        let models = if s.models_3d > 0 { format!(", {} 3D models", s.models_3d) } else { String::new() };
        line(format!(
            "contents:  {} fonts, {} images, {} annotations ({} links), {} form fields{}, {} attachments, {} layers{models}",
            s.fonts,
            s.images,
            s.annotations,
            s.links,
            s.form_fields,
            if s.xfa { " (XFA)" } else { "" },
            s.attachments,
            s.layers
        ))?;
        if let Some(sec) = &s.security {
            let p = &sec.permissions;
            line(format!("security:  {} {} (R{}), print {}, copy {}, modify {}", sec.filter, sec.method, sec.revision, p.print, p.copy, p.modify))?;
        }
        if let Some(pdfa) = &s.pdfa {
            line(format!("pdf/a:     {pdfa}"))?;
        }
        if let Some(mode) = &s.page_mode {
            line(format!("{:<10} {mode}", "page mode:"))?;
        }
        if let Some(layout) = &s.page_layout {
            line(format!("{:<10} {layout}", "page layout:"))?;
        }
        if let Some(mode) = &s.non_full_screen_page_mode {
            line(format!("{:<10} {mode}", "exit mode:"))?;
        }
        if let Some(a) = &s.open_action {
            let what = match (&a.dest, &a.uri) {
                (Some(dest), _) => dest.page.map(|p| format!("goto page {p}")).or_else(|| dest.name.clone()).unwrap_or_else(|| "goto".into()),
                (_, Some(uri)) => uri.clone(),
                _ => a.kind.clone(),
            };
            line(format!("{:<10} {what}", "open:"))?;
        }
    }
    if let Some(s) = &info.size_breakdown {
        let names = ["images", "fonts", "content streams", "metadata", "attachments", "annotations/forms", "structure"];
        let shares = s.shares_percent();
        line(format!("sizes:     {} bytes total", s.total_bytes))?;
        for (i, name) in names.iter().enumerate() {
            if s.by_category[i] > 0 {
                line(format!("  {:<18} {:>10} bytes ({}%)", name, s.by_category[i], shares[i]))?;
            }
        }
        if s.superseded_bytes > 0 || s.incremental_updates > 0 {
            line(format!("  superseded: {} bytes in {} incremental update(s)", s.superseded_bytes, s.incremental_updates))?;
        }
    }
    if let Some(c) = &info.color_inventory {
        line(format!("colours:   {} image(s), {} non-grey{}", c.total_images, c.non_gray_images, c.output_intent.as_ref().map(|o| format!(", output intent {o}")).unwrap_or_default()))?;
        for e in &c.entries {
            let pages: Vec<String> = e.pages.iter().map(|p| p.to_string()).collect();
            line(format!("  {}{} pages {} images {}", e.family, e.detail.as_ref().map(|d| format!(" ({d})")).unwrap_or_default(), pages.join(","), e.image_count))?;
        }
    }
    if let Some(counts) = &info.annotation_counts
        && !counts.is_empty()
    {
        let parts: Vec<String> = counts.iter().map(|c| format!("{} {}", c.count, c.subtype)).collect();
        line(format!("markup:    {}", parts.join(", ")))?;
    }
    if let Some(s) = &info.standards {
        line(format!("standards: {} pass, {} fail, {} warn, {} review ({} ms)", s.pass_count, s.fail_count, s.warn_count, s.review_count, s.elapsed_ms))?;
    }
    for p in &info.pages {
        let kind = p.kind.map(|k| format!("{k:?}")).unwrap_or_default();
        line(format!("page {:>5}  {:>7.1} x {:<7.1}  {:<10} chars {:<6} images {}", p.page, p.width, p.height, kind, p.chars.unwrap_or(0), p.images.unwrap_or(0)))?;
    }
    Ok(())
}
