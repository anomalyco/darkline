use crate::Global;
use crate::input::{Common, Input, parse_pages};
use crate::out::{Fail, line, par_map, par_stream, print_json, r2, schema};
use clap::{Args, ValueEnum};
use reader_core::layers::LayerId;
use reader_core::{Bitmap, CancelToken, Document, PagePreset, PageTheme, PixelRect, Rect, RenderRequest, parse_hex_rgb};
use schemars::JsonSchema;
use serde::Serialize;
use std::io::Write;

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum ImgFormat {
    Png,
    #[value(alias = "jpg")]
    Jpeg,
    Webp,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    #[command(flatten)]
    pub common: Common,
    /// Pixels per point (1 = 72 dpi). Default 2.
    #[arg(long, conflicts_with_all = ["dpi", "width", "height", "thumbnail"])]
    pub scale: Option<f32>,
    /// Dots per inch.
    #[arg(long, conflicts_with_all = ["width", "height", "thumbnail"])]
    pub dpi: Option<f32>,
    /// Output width in pixels (height follows the aspect ratio).
    #[arg(long, conflicts_with = "thumbnail")]
    pub width: Option<u32>,
    /// Output height in pixels (width follows the aspect ratio).
    #[arg(long, conflicts_with_all = ["width", "thumbnail"])]
    pub height: Option<u32>,
    /// Fit each page in a square of this many pixels (thumbnails).
    #[arg(long, value_name = "PX")]
    pub thumbnail: Option<u32>,
    /// Only this region, in page points from the top-left: `x,y,w,h`.
    #[arg(long, visible_alias = "crop", value_name = "X,Y,W,H")]
    pub region: Option<String>,
    /// Render light text on dark paper without changing the PDF.
    #[arg(long)]
    pub dark_pages: bool,
    /// Page appearance: original, sepia, sage, dark, or custom.
    #[arg(long, value_name = "THEME", conflicts_with = "dark_pages")]
    pub page_theme: Option<String>,
    /// Custom page paper colour as #rrggbb (with --page-theme custom).
    #[arg(long, value_name = "#RRGGBB")]
    pub page_paper: Option<String>,
    /// Custom page text colour as #rrggbb (with --page-theme custom).
    #[arg(long, value_name = "#RRGGBB")]
    pub page_ink: Option<String>,
    /// Also invert raster image lightness on dark pages.
    #[arg(long)]
    pub invert_images: bool,
    /// Paper colour: `white` (default, dark with --dark-pages), `transparent`, or `#rrggbb`.
    #[arg(long, default_value = "white")]
    pub background: String,
    /// Image format (default: from the output's extension, else PNG).
    #[arg(long, value_enum)]
    pub format: Option<ImgFormat>,
    /// JPEG quality, 1-100.
    #[arg(long, default_value_t = 85)]
    pub quality: u8,
    /// Output path; `{page}` is the 1-based page, `{stem}` the input's name without extension;
    /// `-` writes one image to stdout. Without -o, a trailing image path (`render FILE.pdf out.png`)
    /// is the output too.
    #[arg(short, long)]
    pub output: Option<String>,
    /// Also (or instead, with no -o) compose the pages into one contact sheet image at this path.
    #[arg(long, value_name = "PATH")]
    pub sheet: Option<String>,
    /// Columns of the contact sheet.
    #[arg(long, default_value_t = 4)]
    pub columns: u32,
    /// Leave out annotation appearances (form fields, stamps).
    #[arg(long)]
    pub no_annotations: bool,
    /// Turn this layer on for this render: its name, id ("12 0"), or unique object number.
    #[arg(long = "layer-on", value_name = "LAYER")]
    pub layer_on: Vec<String>,
    /// Turn this layer off for this render: its name, id ("12 0"), or unique object number.
    #[arg(long = "layer-off", value_name = "LAYER")]
    pub layer_off: Vec<String>,
    /// With --layer-on, also turn off the layer's radio-button group siblings.
    #[arg(long = "preserve-rb")]
    pub preserve_rb: bool,
    /// Rasteriser threads per page (0: automatic).
    #[arg(long, default_value_t = 0)]
    pub raster_threads: u16,
}

#[derive(Serialize, JsonSchema, Clone)]
struct Output {
    file: String,
    page: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    path: String,
    width: u32,
    height: u32,
    scale: f32,
    ms: f32,
    /// False for a completed image. An incomplete page fails before encoding.
    truncated: bool,
}

#[derive(Serialize, JsonSchema)]
struct Tile {
    file: String,
    page: usize,
    /// Pixel box in the sheet: `[x, y, w, h]`.
    rect: [u32; 4],
}

#[derive(Serialize, JsonSchema)]
struct Sheet {
    path: String,
    width: u32,
    height: u32,
    columns: u32,
    tiles: Vec<Tile>,
}

/// `reader.render/1`
#[derive(Serialize, JsonSchema)]
pub struct Rendered {
    schema: String,
    outputs: Vec<Output>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sheet: Option<Sheet>,
}

fn parse_region(s: &str) -> Result<[f32; 4], Fail> {
    let v: Vec<f32> = s.split(',').map(|p| p.trim().parse::<f32>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("--region `{s}` is not x,y,w,h")))?;
    match v[..] {
        [x, y, w, h] if [x, y, w, h].iter().all(|c| c.is_finite()) && w > 0.0 && h > 0.0 && x >= 0.0 && y >= 0.0 => Ok([x, y, w, h]),
        _ => Err(Fail::usage(format!("--region `{s}` is not x,y,w,h with a positive size"))),
    }
}

/// `white`, `transparent`, `#rgb`, `#rrggbb` or `#rrggbbaa` as straight RGBA.
pub fn parse_color(s: &str) -> Result<[u8; 4], Fail> {
    let bad = || Fail::usage(format!("colour `{s}` is not a name (white, black, transparent, red...) or #rrggbb"));
    let named = match s.to_ascii_lowercase().as_str() {
        "white" => Some([255, 255, 255, 255]),
        "black" => Some([0, 0, 0, 255]),
        "transparent" | "none" => Some([255, 255, 255, 0]),
        "red" => Some([220, 30, 30, 255]),
        "green" => Some([30, 160, 60, 255]),
        "blue" => Some([30, 80, 220, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(c);
    }
    let h = s.strip_prefix('#').ok_or_else(bad)?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let hex = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).map(|v| if n == 1 { v * 17 } else { v }).map_err(|_| bad());
    match h.len() {
        3 => Ok([hex(0, 1)?, hex(1, 1)?, hex(2, 1)?, 255]),
        6 => Ok([hex(0, 2)?, hex(2, 2)?, hex(4, 2)?, 255]),
        8 => Ok([hex(0, 2)?, hex(2, 2)?, hex(4, 2)?, hex(6, 2)?]),
        _ => Err(bad()),
    }
}

pub fn encode(bm_w: u32, bm_h: u32, rgba: &[u8], fmt: ImgFormat, quality: u8, out: &mut Vec<u8>) -> Result<(), Fail> {
    match fmt {
        ImgFormat::Png => crate::cmd::images::encode_png(bm_w, bm_h, 4, rgba, out),
        ImgFormat::Jpeg => {
            let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            let enc = jpeg_encoder::Encoder::new(out, quality.clamp(1, 100));
            enc.encode(&rgb, bm_w.min(65535) as u16, bm_h.min(65535) as u16, jpeg_encoder::ColorType::Rgb).map_err(|e| Fail::io(format!("JPEG: {e}")))
        }
        ImgFormat::Webp => {
            let bytes = reader_export::images::encode_rgba(bm_w, bm_h, rgba, reader_export::images::PageImageFormat::Webp, quality)?;
            out.extend_from_slice(&bytes);
            Ok(())
        }
    }
}

/// One page with `on` then `off` applied to the document's default layer state.
pub fn render_page(doc: &Document, req: &RenderRequest, on: &[LayerId], off: &[LayerId], preserve_rb: bool) -> Result<(Bitmap, f32), Fail> {
    let t0 = std::time::Instant::now();
    let cancel = CancelToken::new();
    let bm = if on.is_empty() && off.is_empty() {
        doc.render(req, &cancel)?
    } else {
        doc.render_with_layers(req, on, off, preserve_rb, &cancel)?
    };
    Ok((bm.require_complete(req.page)?, t0.elapsed().as_secs_f32() * 1000.0))
}

/// Resolve every `--layer-on` / `--layer-off` query once for a document: its exact name, its
/// id (`"12 0"`), or a bare object number only one group has.
fn resolve_layers(doc: &Document, on: &[String], off: &[String], file: &str) -> Result<(Vec<LayerId>, Vec<LayerId>), Fail> {
    if on.is_empty() && off.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let catalog = doc.layers();
    let resolve = |query: &str| -> Result<LayerId, Fail> {
        let Some(catalog) = &catalog else {
            return Err(Fail::usage(format!("`{file}` has no layers, so `{query}` names nothing")));
        };
        catalog.resolve_name_or_id(query).ok_or_else(|| {
            let names: Vec<&str> = catalog.groups.iter().map(|g| g.name.as_str()).collect();
            let known = if names.is_empty() { "it has none".to_string() } else { format!("its layers are: {}", names.join(", ")) };
            Fail::usage(format!("no layer `{query}` in `{file}`")).hint(known)
        })
    };
    let on = on.iter().map(|q| resolve(q)).collect::<Result<Vec<_>, _>>()?;
    let off = off.iter().map(|q| resolve(q)).collect::<Result<Vec<_>, _>>()?;
    Ok((on, off))
}

fn stem(name: &str) -> String {
    if name == "-" {
        return "stdin".into();
    }
    std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "doc".into())
}

/// Whether `s` names an image to write (a .png, .jpg, .jpeg or .webp, not a PDF that happens to).
fn image_output(s: &str) -> bool {
    let ext = std::path::Path::new(s).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "webp")) {
        return false;
    }
    use std::io::Read;
    let mut head = [0u8; 1024];
    if let Ok(mut f) = std::fs::File::open(s)
        && let Ok(n) = f.read(&mut head)
        && head[..n].windows(5).any(|w| w == b"%PDF-")
    {
        return false;
    }
    true
}

/// Rasteriser threads for a single-page render, bounded by `--threads` (0: automatic).
/// Returns 0 for a single thread so `RenderRequest::threads == 0` stays on the calling
/// thread instead of spawning and tearing down a 1-thread pool per page.
fn raster_for(threads: usize) -> u16 {
    let n = if threads > 0 { threads } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) };
    if n <= 1 { 0 } else { n.min(8) as u16 }
}

pub fn run(a: &RenderArgs, g: &Global) -> Result<(), Fail> {
    let region = a.region.as_deref().map(parse_region).transpose()?;
    let page_preset = a
        .page_theme
        .as_deref()
        .map(|s| PagePreset::parse(s).ok_or_else(|| Fail::usage(format!("--page-theme `{s}` is not original, sepia, sage, dark, or custom"))))
        .transpose()?;
    let page_paper = match &a.page_paper {
        Some(s) => parse_hex_rgb(s).ok_or_else(|| Fail::usage(format!("--page-paper `{s}` is not #rrggbb")))?,
        None => PageTheme::DEFAULT_CUSTOM_PAPER,
    };
    let page_ink = match &a.page_ink {
        Some(s) => parse_hex_rgb(s).ok_or_else(|| Fail::usage(format!("--page-ink `{s}` is not #rrggbb")))?,
        None => PageTheme::DEFAULT_CUSTOM_INK,
    };
    let keep_images = !a.invert_images;
    let theme = match page_preset {
        Some(preset) => preset.resolve(page_paper, page_ink, keep_images),
        None if a.dark_pages => PagePreset::Dark.resolve(page_paper, page_ink, keep_images),
        None => PageTheme::Original,
    };
    let bg = parse_color(&a.background)?;
    // `render FILE.pdf out.png`: the second path is where the image goes, as -o would say.
    let mut common = a.common.clone();
    let mut output = a.output.clone();
    if output.is_none() {
        if common.files.len() >= 2 && common.files.last().is_some_and(|f| image_output(f)) {
            output = common.files.pop();
        } else if common.files.len() == 1
            && let Some(only) = common.files.first().filter(|f| image_output(f))
        {
            return Err(Fail::usage(format!("`{only}` looks like the image to write, not the PDF to read: give the input first, as `render FILE.pdf {only}` or `render -o {only} FILE.pdf`")));
        }
    }
    let files = common.inputs()?;
    let output = match (&output, &a.sheet) {
        (Some(o), _) => Some(o.clone()),
        (None, Some(_)) => None,
        (None, None) => Some(if files.len() > 1 { "{stem}-page-{page}.png".to_string() } else { "page-{page}.png".to_string() }),
    };
    if output.as_ref().is_some_and(|o| o.contains("{stem}")) {
        crate::write::OutputPaths::check_stems(&files, stem)?;
    }
    if files.len() > 1 && output.as_deref() == Some("-") {
        return Err(Fail::usage("`-o -` writes a single image; select one page with --pages"));
    }
    if files.len() > 1 && output.as_ref().is_some_and(|o| !o.contains("{stem}")) {
        return Err(Fail::usage("several files need `{stem}` in --output"));
    }
    let many = files.len() > 1;
    let inputs = crate::write::InputPaths::new(&files);
    let mut paths = crate::write::OutputPaths::default();
    if let Some(path) = &a.sheet {
        inputs.check_export(path)?;
        paths.reserve(path)?;
    }
    let fmt_for = |path: &str| {
        a.format.unwrap_or_else(|| {
            let l = path.to_ascii_lowercase();
            if l.ends_with(".webp") { ImgFormat::Webp } else if l.ends_with(".jpg") || l.ends_with(".jpeg") { ImgFormat::Jpeg } else { ImgFormat::Png }
        })
    };
    struct Plan {
        input: std::sync::Arc<Input>,
        doc: Document,
        pages: Vec<usize>,
        on_ids: Vec<LayerId>,
        off_ids: Vec<LayerId>,
        page_paths: Vec<String>,
    }
    let password = common.password.get()?;
    let mut plans: Vec<Plan> = Vec::new();
    let mut fails = crate::out::Failures::default();
    for name in &files {
        let plan = (|| -> Result<Plan, Fail> {
            let input = Input::open(name, password)?;
            let base = input.doc()?;
            // Rendering page 1 alone does not need every later page laid out.
            let fast_first = a.common.pages == "1" && base.page_count() > 0;
            let settled = if fast_first { None } else { crate::input::settle_ref(base)? };
            let doc = settled.as_ref().unwrap_or(base).clone();
            let pages = parse_pages(&a.common.pages, doc.page_count(), false)?;
            let (on_ids, off_ids) = resolve_layers(&doc, &a.layer_on, &a.layer_off, &input.name)?;
            let stem = stem(&input.name);
            let page_path = |o: &str, p: usize| o.replace("{page}", &(p + 1).to_string()).replace("{stem}", &stem);
            let mut page_paths = Vec::new();
            if let Some(o) = &output {
                if o == "-" && (pages.len() != 1 || many) {
                    return Err(Fail::usage("`-o -` writes a single image; select one page with --pages"));
                }
                if pages.len() > 1 && !o.contains("{page}") {
                    // The name to send, not only what's missing: an agent's pages_vis.png.
                    let eg = match o.rsplit_once('.') {
                        Some((stem, ext)) if !stem.is_empty() && !ext.contains('/') => format!("{stem}-{{page}}.{ext}"),
                        _ => format!("{o}-{{page}}"),
                    };
                    return Err(Fail::usage(format!("several pages need `{{page}}` in --output, as in `{eg}`")));
                }
                // Check the whole selection before any worker can write a page, and before
                // reserving any output, so a failed input leaves no reservation behind.
                for &p in &pages {
                    let path = page_path(o, p);
                    inputs.check_export(&path)?;
                    page_paths.push(path);
                }
            }
            Ok(Plan { input, doc, pages, on_ids, off_ids, page_paths })
        })();
        match plan {
            Ok(plan) => {
                if a.sheet.is_some() || many || plan.pages.len() > 1 {
                    for path in &plan.page_paths {
                        paths.reserve(path).map_err(|e| e.file(name))?;
                    }
                }
                plans.push(plan);
            }
            Err(e) => {
                if !many || e.code == "broken_pipe" {
                    return Err(e.file(name));
                }
                fails.add(e.file(name), g.json);
            }
        }
    }
    let thumb_px = a.thumbnail.unwrap_or(256);
    let render_one = |plan: &Plan, doc: &Document, raster: u16, p: usize| -> Result<(Output, Option<Bitmap>), Fail> {
        let size = doc.page_size(p)?;
        let (rw, rh) = region.map_or((size.w, size.h), |r| (r[2], r[3]));
        let scale = match (a.scale, a.dpi, a.width, a.height, a.thumbnail) {
            (Some(s), ..) => s,
            (_, Some(d), ..) => d / 72.0,
            (_, _, Some(w), _, _) => w as f32 / rw,
            (_, _, _, Some(h), _) => h as f32 / rh,
            (_, _, _, _, Some(t)) => t as f32 / rw.max(rh),
            _ if output.is_none() => thumb_px as f32 / rw.max(rh),
            _ => 2.0,
        };
        let mut req = RenderRequest::page(p, scale).threads(raster);
        req.annotations = !a.no_annotations;
        req.theme = theme;
        req.background = bg;
        if let Some([x, y, w, h]) = region {
            req = req.region(PixelRect::covering(Rect::from_xywh(x, y, w, h), scale));
            // One-shot region export renders a single crop per page and never reuses a list.
            req.display_list = false;
        }
        let (bm, ms) = render_page(doc, &req, &plan.on_ids, &plan.off_ids, a.preserve_rb)?;
        // A one-shot CLI worker won't revisit a page on this thread: release per-thread decoded
        // images, fonts and pages before the next one (viewer/gui reuse is untouched).
        reader_core::trim_thread_caches();
        let mut path = String::new();
        if let Some(o) = &output {
            let stem = stem(&plan.input.name);
            path = o.replace("{page}", &(p + 1).to_string()).replace("{stem}", &stem);
            let mut buf = Vec::new();
            encode(bm.width, bm.height, &bm.data, fmt_for(&path), a.quality, &mut buf)?;
            crate::write::write_file(&path, &buf)?;
        }
        let out = Output { file: plan.input.name.clone(), page: p + 1, path, width: bm.width, height: bm.height, scale: r2(scale), ms: r2(ms), truncated: bm.truncated };
        Ok((out, a.sheet.is_some().then_some(bm)))
    };
    // Many pages: one page per worker. One page: the rasteriser's own threads, bounded by
    // --threads (batch gives each concurrent job --threads 1, so jobs don't oversubscribe).
    let plan_raster = |plan: &Plan| -> u16 { if a.raster_threads > 0 { a.raster_threads } else if plan.pages.len() == 1 { raster_for(g.threads) } else { 0 } };
    let sheet_back = if bg[3] == 0 { [255, 255, 255, 0] } else if theme.is_dark() { theme.paper() } else { [235, 235, 235, 255] };
    let mut outputs = Vec::new();
    let mut thumbs: Vec<(String, usize, Bitmap)> = Vec::new();
    let sheet_png = a.sheet.as_ref().is_some_and(|path| fmt_for(path) == ImgFormat::Png);
    let planned_sheet = if a.sheet.is_some() {
        let total_pages = plans.iter().try_fold(0usize, |acc, p| acc.checked_add(p.pages.len())).ok_or_else(|| Fail::usage("contact sheet has too many pages"))?;
        Some(sheet_layout(total_pages, a.columns, thumb_px)?)
    } else {
        None
    };
    let sheet = if sheet_png && let (Some(path), Some(layout)) = (&a.sheet, planned_sheet) {
        if plans.is_empty() {
            std::mem::take(&mut fails).finish()?;
        }
        // Allocate band buffers (and probe png's 3 * row_bytes scanline buffers) before opening
        // the temporary output file or calling `stream_writer_with_size`, which uses `vec!`.
        let bufs = alloc_sheet_buffers(layout, thumb_px, sheet_back)?;
        let mut sheet_err: Option<Fail> = None;
        Some(crate::write::write_stream(path, |out| {
            let tiles = encode_sheet_png_with_bufs(out, layout, thumb_px, sheet_back, bufs, |sink| {
                for plan in &plans {
                    let r = (|| -> Result<(), Fail> {
                        let doc = &plan.doc;
                        let raster = plan_raster(plan);
                        let workers = if plan.pages.len() == 1 { 1 } else { g.threads };
                        let mut err: Option<Fail> = None;
                        par_stream(&plan.pages, workers, |&p| render_one(plan, doc, raster, p), |_, r| match r {
                            Ok((o, bm)) => {
                                let (file, page) = (o.file.clone(), o.page);
                                outputs.push(o);
                                if let Some(bm) = bm
                                    && let Err(e) = sink.push(file, page, &bm)
                                {
                                    sheet_err = Some(e);
                                    return false;
                                }
                                true
                            }
                            Err(e) => {
                                err = Some(e);
                                false
                            }
                        });
                        if let Some(e) = err {
                            return Err(e);
                        }
                        Ok(())
                    })();
                    if let Some(e) = sheet_err.take() {
                        return Err(e);
                    }
                    if let Err(e) = r {
                        if !many || e.code == "broken_pipe" {
                            return Err(e.file(&plan.input.name));
                        }
                        fails.add(e.file(&plan.input.name), g.json);
                    }
                }
                std::mem::take(&mut fails).finish()?;
                Ok(())
            })?;
            Ok(Sheet { path: path.clone(), width: layout.w, height: layout.h, columns: layout.cols, tiles })
        })?)
    } else {
        for plan in &plans {
            let r = (|| -> Result<(), Fail> {
                let doc = &plan.doc;
                let raster = plan_raster(plan);
                let results = par_map(&plan.pages, if plan.pages.len() == 1 { 1 } else { g.threads }, |&p| render_one(plan, doc, raster, p));
                for r in results {
                    let (o, bm) = r?;
                    if let Some(bm) = bm {
                        thumbs.push((o.file.clone(), o.page, bm));
                    }
                    outputs.push(o);
                }
                Ok(())
            })();
            if let Err(e) = r {
                if !many || e.code == "broken_pipe" {
                    return Err(e.file(&plan.input.name));
                }
                fails.add(e.file(&plan.input.name), g.json);
            }
        }
        fails.finish()?;
        match &a.sheet {
            Some(path) => Some(contact_sheet(path, &thumbs, a.columns.max(1), thumb_px, sheet_back, fmt_for(path), a.quality)?),
            None => None,
        }
    };
    if output.as_deref() == Some("-") {
        return Ok(());
    }
    if g.json {
        return print_json(&Rendered { schema: schema("render"), outputs, sheet });
    }
    for o in outputs.iter().filter(|o| !o.path.is_empty()) {
        line(format!("{} ({}x{}, page {})", o.path, o.width, o.height, o.page))?;
    }
    if let Some(s) = &sheet {
        line(format!("{} ({}x{}, {} pages)", s.path, s.width, s.height, s.tiles.len()))?;
    }
    Ok(())
}

/// Max PNG dimension is 2^31 - 1; the sheet layout is validated with checked arithmetic so
/// an absurd `--thumbnail` or `--columns` fails cleanly before allocating or rendering.
#[derive(Clone, Copy, Debug)]
struct SheetLayout {
    total: u32,
    gap: u32,
    cols: u32,
    rows: u32,
    w: u32,
    h: u32,
    row_bytes: usize,
}

fn sheet_too_big() -> Fail {
    Fail::usage("contact sheet dimensions exceed the maximum supported size")
}

fn sheet_layout(total_pages: usize, columns: u32, tile: u32) -> Result<SheetLayout, Fail> {
    if tile == 0 {
        return Err(Fail::usage("--thumbnail must be at least 1"));
    }
    let total = u32::try_from(total_pages).map_err(|_| Fail::usage("contact sheet has too many pages"))?;
    let gap = (tile / 16).max(4);
    let cols = columns.max(1).min(total.max(1));
    let rows = total.div_ceil(cols).max(1);
    let dim = |n: u32| -> Option<u32> {
        let tiles = n.checked_mul(tile)?;
        let gaps = n.checked_add(1)?.checked_mul(gap)?;
        let v = tiles.checked_add(gaps)?;
        (v != 0 && v <= i32::MAX as u32).then_some(v)
    };
    let w = dim(cols).ok_or_else(sheet_too_big)?;
    let h = dim(rows).ok_or_else(sheet_too_big)?;
    let row_bytes = usize::try_from(w).ok().and_then(|w| w.checked_mul(4)).ok_or_else(sheet_too_big)?;
    // `png::StreamWriter` tracks remaining bytes as `row_bytes * h` in an unchecked `usize`.
    usize::try_from(h).ok().and_then(|h| row_bytes.checked_mul(h)).ok_or_else(sheet_too_big)?;
    Ok(SheetLayout { total, gap, cols, rows, w, h, row_bytes })
}

fn fill_rgba(buf: &mut [u8], color: [u8; 4]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&color);
    }
}

fn alloc_filled(row_bytes: usize, rows: u32, color: [u8; 4]) -> Result<Vec<u8>, Fail> {
    let len = usize::try_from(rows).ok().and_then(|r| row_bytes.checked_mul(r)).ok_or_else(|| Fail::usage("contact sheet buffer is too large"))?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).map_err(|_| Fail::usage("contact sheet buffer is too large"))?;
    buf.resize(len, 0);
    fill_rgba(&mut buf, color);
    Ok(buf)
}

/// Scaled tile geometry for page `i`: `[x, y, w, h]` in sheet pixels and the scale factor.
/// `None` for an empty bitmap so it gets no tile.
fn tile_place(layout: &SheetLayout, tile: u32, i: usize, bm: &Bitmap) -> Option<([u32; 4], f32)> {
    if bm.width == 0 || bm.height == 0 {
        return None;
    }
    let i = i as u32;
    let (c, r) = (i % layout.cols, i / layout.cols);
    let k = (tile as f32 / bm.width.max(bm.height) as f32).min(1.0);
    let tw = ((bm.width as f32 * k).round() as u32).max(1).min(tile);
    let th = ((bm.height as f32 * k).round() as u32).max(1).min(tile);
    let x0 = layout.gap + c * (tile + layout.gap) + (tile - tw) / 2;
    let y0 = layout.gap + r * (tile + layout.gap) + (tile - th) / 2;
    Some(([x0, y0, tw, th], k))
}

/// Blit `bm` scaled by `k` into `dst` at `rect` = `[x, y, w, h]` (already clamped).
fn blit_tile(dst: &mut [u8], dst_w: u32, rect: [u32; 4], k: f32, bm: &Bitmap) {
    let [x0, y0, tw, th] = rect;
    let w = bm.width as usize;
    let dst_w = dst_w as usize;
    for y in 0..th as usize {
        let sy = (((y as f32 + 0.5) / k) as u32).min(bm.height - 1) as usize;
        let srow = sy * w;
        let drow = (y0 as usize + y) * dst_w + x0 as usize;
        for x in 0..tw as usize {
            let sx = (((x as f32 + 0.5) / k) as u32).min(bm.width - 1) as usize;
            let s = (srow + sx) * 4;
            let d = (drow + x) * 4;
            dst[d..d + 4].copy_from_slice(&bm.data[s..s + 4]);
        }
    }
}

/// A `Write` that remembers the first write or flush error, because png's buffered chunk
/// writers ignore errors in their `Drop` implementations; `finish` still sees the failure.
struct StickyWrite<'a> {
    inner: &'a mut dyn Write,
    err: &'a mut Option<std::io::Error>,
}

impl Write for StickyWrite<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(e) = self.err.as_ref() {
            return Err(std::io::Error::new(e.kind(), e.to_string()));
        }
        match self.inner.write(buf) {
            Ok(n) => Ok(n),
            Err(e) => {
                // `write_all` retries `Interrupted`; latching it would spin forever.
                if e.kind() != std::io::ErrorKind::Interrupted {
                    *self.err = Some(std::io::Error::new(e.kind(), e.to_string()));
                }
                Err(e)
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(e) = self.err.as_ref() {
            return Err(std::io::Error::new(e.kind(), e.to_string()));
        }
        match self.inner.flush() {
            Ok(()) => Ok(()),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::Interrupted {
                    *self.err = Some(std::io::Error::new(e.kind(), e.to_string()));
                }
                Err(e)
            }
        }
    }
}

/// One row band of a contact sheet streamed into a `png::StreamWriter`.
struct PngSheet<'a, W: Write> {
    sw: png::StreamWriter<'a, W>,
    layout: SheetLayout,
    tile: u32,
    back: [u8; 4],
    gap_buf: Vec<u8>,
    band: Vec<u8>,
    tiles: Vec<Tile>,
    placed: usize,
    rows_written: u32,
}

impl<'a, W: Write> PngSheet<'a, W> {
    fn new(mut sw: png::StreamWriter<'a, W>, layout: SheetLayout, tile: u32, back: [u8; 4], (gap_buf, band): (Vec<u8>, Vec<u8>)) -> Result<Self, Fail> {
        sw.write_all(&gap_buf).map_err(|e| Fail::io(e.to_string()))?;
        Ok(Self { sw, layout, tile, back, gap_buf, band, tiles: Vec::new(), placed: 0, rows_written: 0 })
    }

    fn flush_band(&mut self) -> Result<(), Fail> {
        self.sw.write_all(&self.band).map_err(|e| Fail::io(e.to_string()))?;
        self.sw.write_all(&self.gap_buf).map_err(|e| Fail::io(e.to_string()))?;
        fill_rgba(&mut self.band, self.back);
        Ok(())
    }

    fn push_tile(&mut self, file: String, page: usize, bm: &Bitmap) -> Result<(), Fail> {
        if let Some((rect, k)) = tile_place(&self.layout, self.tile, self.placed, bm) {
            let band_rect = [rect[0], (self.tile - rect[3]) / 2, rect[2], rect[3]];
            blit_tile(&mut self.band, self.layout.w, band_rect, k, bm);
            self.tiles.push(Tile { file, page, rect });
        }
        self.placed += 1;
        if self.placed.is_multiple_of(self.layout.cols as usize) || self.placed == self.layout.total as usize {
            self.flush_band()?;
            self.rows_written += 1;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<Tile>, Fail> {
        while self.rows_written < self.layout.rows {
            self.flush_band()?;
            self.rows_written += 1;
        }
        self.sw.finish().map_err(|e| Fail::io(e.to_string()))?;
        Ok(self.tiles)
    }
}

trait SheetSink {
    fn push(&mut self, file: String, page: usize, bm: &Bitmap) -> Result<(), Fail>;
}

impl<W: Write> SheetSink for PngSheet<'_, W> {
    fn push(&mut self, file: String, page: usize, bm: &Bitmap) -> Result<(), Fail> {
        self.push_tile(file, page, bm)
    }
}

fn alloc_sheet_buffers(layout: SheetLayout, tile: u32, back: [u8; 4]) -> Result<(Vec<u8>, Vec<u8>), Fail> {
    let gap_buf = alloc_filled(layout.row_bytes, layout.gap, back)?;
    let band = alloc_filled(layout.row_bytes, tile, back)?;
    // `png::StreamWriter::new` allocates three `row_bytes` scanline buffers infallibly via `vec!`.
    let scanlines = layout.row_bytes.checked_mul(3).ok_or_else(|| Fail::usage("contact sheet buffer is too large"))?;
    let mut probe = Vec::<u8>::new();
    probe.try_reserve_exact(scanlines).map_err(|_| Fail::usage("contact sheet buffer is too large"))?;
    drop(probe);
    Ok((gap_buf, band))
}

#[cfg(test)]
fn encode_sheet_png(out: &mut dyn Write, layout: SheetLayout, tile: u32, back: [u8; 4], fill: impl FnOnce(&mut dyn SheetSink) -> Result<(), Fail>) -> Result<Vec<Tile>, Fail> {
    let bufs = alloc_sheet_buffers(layout, tile, back)?;
    encode_sheet_png_with_bufs(out, layout, tile, back, bufs, fill)
}

/// Stream a PNG contact sheet one row band at a time, holding only one band and 64 KiB output
/// buffers. `fill` calls `push` for each page in order; `finish` pads the remaining rows.
fn encode_sheet_png_with_bufs(out: &mut dyn Write, layout: SheetLayout, tile: u32, back: [u8; 4], bufs: (Vec<u8>, Vec<u8>), fill: impl FnOnce(&mut dyn SheetSink) -> Result<(), Fail>) -> Result<Vec<Tile>, Fail> {
    let mut buf_out = std::io::BufWriter::with_capacity(64 * 1024, out);
    let mut sticky_err: Option<std::io::Error> = None;
    let mut enc = png::Encoder::new(StickyWrite { inner: &mut buf_out, err: &mut sticky_err }, layout.w, layout.h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    // `Compression::Fast` and `Fastest` use fdeflate 0.3.7, whose `finish` unwraps the final
    // Adler-32 write on a fallible `Write`. `Level(1)` routes through flate2 (zlib-rs), returning
    // write errors cleanly, and `Filter::Up` keeps the streaming sink fast and files smaller.
    enc.set_deflate_compression(png::DeflateCompression::Level(1));
    enc.set_filter(png::Filter::Up);
    let mut wr = enc.write_header().map_err(|e| Fail::io(e.to_string()))?;
    let sw = wr.stream_writer_with_size(64 * 1024).map_err(|e| Fail::io(e.to_string()))?;
    let mut sheet = PngSheet::new(sw, layout, tile, back, bufs)?;
    fill(&mut sheet)?;
    let tiles = sheet.finish()?;
    wr.finish().map_err(|e| Fail::io(e.to_string()))?;
    if let Some(e) = sticky_err {
        return Err(Fail::io(e.to_string()));
    }
    Ok(tiles)
}

/// Pages scaled into `tile`-pixel cells, `columns` wide, with a gap (non-PNG sheets).
fn contact_sheet(path: &str, pages: &[(String, usize, Bitmap)], columns: u32, tile: u32, back: [u8; 4], fmt: ImgFormat, quality: u8) -> Result<Sheet, Fail> {
    let layout = sheet_layout(pages.len(), columns, tile)?;
    let mut img = alloc_filled(layout.row_bytes, layout.h, back)?;
    let mut tiles = Vec::new();
    for (i, (file, page, bm)) in pages.iter().enumerate() {
        let Some((rect, k)) = tile_place(&layout, tile, i, bm) else { continue; };
        blit_tile(&mut img, layout.w, rect, k, bm);
        tiles.push(Tile { file: file.clone(), page: *page, rect });
    }
    let mut buf = Vec::new();
    encode(layout.w, layout.h, &img, fmt, quality, &mut buf)?;
    crate::write::write_file(path, &buf)?;
    Ok(Sheet { path: path.to_string(), width: layout.w, height: layout.h, columns: layout.cols, tiles })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_core::Transform;

    #[test]
    fn raster_for_avoids_single_thread_pool() {
        assert_eq!(raster_for(1), 0);
        assert_eq!(raster_for(2), 2);
        assert_eq!(raster_for(4), 4);
        assert_eq!(raster_for(32), 8);
    }

    #[test]
    fn sheet_layout_rejects_overflow_and_zero() {
        let bad = |total, cols, tile| {
            let e = sheet_layout(total, cols, tile).unwrap_err();
            assert_eq!(e.code, "invalid_argument", "total {total} cols {cols} tile {tile}");
        };
        bad(1, 4, 0);
        bad(1, 4, u32::MAX);
        bad(1, 4, i32::MAX as u32);
        bad(4, 4, 600_000_000);
        bad(usize::MAX, 4, 64);
        bad(u32::MAX as usize, u32::MAX, 1);
    }

    fn syn_bm(w: u32, h: u32, seed: u8) -> Bitmap {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for i in 0..w * h {
            let b = i as u8;
            data.extend_from_slice(&[
                b.wrapping_mul(37).wrapping_add(seed),
                b.wrapping_mul(17).wrapping_add(seed.wrapping_mul(3)),
                b.wrapping_mul(5).wrapping_add(seed),
                if (i + u32::from(seed)).is_multiple_of(5) { seed.wrapping_mul(7).wrapping_add(100) } else { 255 },
            ]);
        }
        Bitmap { width: w, height: h, data, page_to_pixel: Transform::default(), truncated: false, provisional: false }
    }

    fn decode_png(bytes: &[u8]) -> (u32, u32, png::ColorType, png::BitDepth, Vec<u8>) {
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, info.color_type, info.bit_depth, buf)
    }

    fn encode_pages(pages: &[(String, usize, Bitmap)], layout: SheetLayout, tile: u32, back: [u8; 4]) -> Result<(Vec<u8>, Vec<Tile>), Fail> {
        let mut out = Vec::new();
        let tiles = encode_sheet_png(&mut out, layout, tile, back, |sink| {
            for (file, page, bm) in pages {
                sink.push(file.clone(), *page, bm)?;
            }
            Ok(())
        })?;
        Ok((out, tiles))
    }

    #[test]
    fn streamed_png_sheet_matches_contact_sheet() {
        let back = [235, 235, 235, 255];
        let dir = std::env::temp_dir().join(format!("reader-cli-sheet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        type Case = (Vec<(u32, u32)>, u32, u32);
        let cases: Vec<Case> = vec![
            (vec![], 3, 48),
            (vec![(40, 80)], 3, 48),
            (vec![(40, 80), (90, 30), (50, 50), (200, 150), (10, 12)], 3, 48),
            (vec![(40, 80), (90, 30), (50, 50), (200, 150), (10, 12), (64, 64)], 3, 48),
            (vec![(40, 80), (0, 0), (0, 10), (90, 30)], 2, 48),
        ];
        for (ci, (dims, cols, tile)) in cases.into_iter().enumerate() {
            let pages: Vec<(String, usize, Bitmap)> = dims.iter().enumerate().map(|(i, &(w, h))| (format!("f{}.pdf", i % 2), i + 1, syn_bm(w, h, i as u8))).collect();
            let layout = sheet_layout(pages.len(), cols, tile).unwrap();
            let (streamed, stream_tiles) = encode_pages(&pages, layout, tile, back).unwrap();
            let path = dir.join(format!("sheet-{ci}.png"));
            let sheet = contact_sheet(path.to_str().unwrap(), &pages, cols, tile, back, ImgFormat::Png, 85).unwrap();
            assert_eq!(sheet.width, layout.w, "case {ci}");
            assert_eq!(sheet.height, layout.h, "case {ci}");
            assert_eq!(serde_json::to_value(&stream_tiles).unwrap(), serde_json::to_value(&sheet.tiles).unwrap(), "case {ci}");
            let a = decode_png(&streamed);
            let b = decode_png(&std::fs::read(&path).unwrap());
            assert_eq!(a, b, "case {ci}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct FailAfter {
        limit: usize,
        written: usize,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.written >= self.limit {
                return Err(std::io::Error::other("write limit reached"));
            }
            let n = buf.len().min(self.limit - self.written);
            self.written += n;
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn streamed_png_sheet_reports_write_failure_without_panic() {
        let back = [235, 235, 235, 255];
        let tile = 16;
        let pages = vec![("a.pdf".to_string(), 1, syn_bm(20, 30, 3)), ("b.pdf".to_string(), 2, syn_bm(40, 12, 7))];
        let layout = sheet_layout(pages.len(), 2, tile).unwrap();
        let (full, tiles) = encode_pages(&pages, layout, tile, back).unwrap();
        assert_eq!(tiles.len(), 2);
        let len = full.len();
        let mut limits = vec![0, 1, len / 2];
        limits.extend(len.saturating_sub(32)..len);
        limits.sort_unstable();
        limits.dedup();
        for limit in limits {
            let mut out = FailAfter { limit, written: 0 };
            let r = encode_sheet_png(&mut out, layout, tile, back, |sink| {
                for (file, page, bm) in &pages {
                    sink.push(file.clone(), *page, bm)?;
                }
                Ok(())
            });
            assert!(r.is_err(), "limit {limit} of {len} was accepted");
        }
    }

    #[test]
    fn sticky_write_does_not_latch_interrupted() {
        struct InterruptOnce {
            armed: bool,
            buf: Vec<u8>,
        }
        impl Write for InterruptOnce {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.armed {
                    self.armed = false;
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                }
                self.buf.extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut inner = InterruptOnce { armed: true, buf: Vec::new() };
        let mut err = None;
        let mut sw = StickyWrite { inner: &mut inner, err: &mut err };
        sw.write_all(b"abcdef").unwrap();
        sw.flush().unwrap();
        assert!(err.is_none());
        assert_eq!(inner.buf, b"abcdef");
    }
}
