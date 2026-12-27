use crate::Global;
use crate::input::{Common, Input};
use crate::out::{Fail, line, par_map, par_stream, print_json, r2, schema};
use clap::{Args, ValueEnum};
use reader_core::layers::LayerId;
use reader_core::{Bitmap, CancelToken, Document, PageTheme, PixelRect, RenderRequest};
use schemars::JsonSchema;
use serde::Serialize;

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
        [x, y, w, h] if w > 0.0 && h > 0.0 && x >= 0.0 && y >= 0.0 => Ok([x, y, w, h]),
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

pub fn run(a: &RenderArgs, g: &Global) -> Result<(), Fail> {
    let region = a.region.as_deref().map(parse_region).transpose()?;
    let theme = PageTheme::from_dark(a.dark_pages);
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
            let doc = input.doc()?;
            let pages = common.pages(&input)?;
            let (on_ids, off_ids) = resolve_layers(doc, &a.layer_on, &a.layer_off, &input.name)?;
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
            Ok(Plan { input, pages, on_ids, off_ids, page_paths })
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
            req = req.region(PixelRect::new((x * scale) as u32, (y * scale) as u32, (w * scale).ceil() as u32, (h * scale).ceil() as u32));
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
    let raster_for = |plan: &Plan| -> u16 {
        if a.raster_threads > 0 {
            return a.raster_threads;
        }
        if plan.pages.len() == 1 {
            let n = if g.threads > 0 { g.threads } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) };
            n.min(8) as u16
        } else {
            0
        }
    };
    let sheet_back = if bg[3] == 0 { [255, 255, 255, 0] } else if a.dark_pages { theme.paper() } else { [235, 235, 235, 255] };
    let mut outputs = Vec::new();
    let mut thumbs: Vec<(String, usize, Bitmap)> = Vec::new();
    let sheet_png = a.sheet.as_ref().is_some_and(|path| fmt_for(path) == ImgFormat::Png);
    let sheet = if sheet_png && let Some(path) = &a.sheet {
        Some(crate::write::write_stream(path, |out| {
            let total = plans.iter().map(|p| p.pages.len()).sum::<usize>() as u32;
            let gap = (thumb_px / 16).max(4);
            let cols = a.columns.max(1).min(total.max(1));
            let rows = total.div_ceil(cols).max(1);
            let w = cols * thumb_px + (cols + 1) * gap;
            let h = rows * thumb_px + (rows + 1) * gap;
            // Compress rows as bands are filled, so only the compressed image is held; the PNG
            // chunks match encoding the whole sheet at once (byte-identical output).
            let mut png = RowPng::new(w as usize * 4)?;
            let fill = |buf: &mut [u8]| {
                for px in buf.as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&sheet_back);
                }
            };
            let mut gap_buf = vec![0u8; w as usize * gap as usize * 4];
            fill(&mut gap_buf);
            png.rows(&gap_buf)?;
            let mut band = vec![0u8; w as usize * thumb_px as usize * 4];
            fill(&mut band);
            let mut tiles = Vec::new();
            let mut placed = 0usize;
            let mut rows_written = 0u32;
            for plan in &plans {
                let r = (|| -> Result<(), Fail> {
                    let doc = plan.input.doc()?;
                    let raster = raster_for(plan);
                    let workers = if plan.pages.len() == 1 { 1 } else { g.threads };
                    let mut err: Option<Fail> = None;
                    par_stream(&plan.pages, workers, |&p| render_one(plan, doc, raster, p), |_, r| match r {
                        Ok((o, bm)) => {
                            let (file, page) = (o.file.clone(), o.page);
                            outputs.push(o);
                            if let Some(bm) = bm {
                                let i = placed as u32;
                                let (c, row) = (i % cols, i / cols);
                                let k = (thumb_px as f32 / bm.width.max(bm.height) as f32).min(1.0);
                                let (tw, th) = (((bm.width as f32 * k).round() as u32).max(1), ((bm.height as f32 * k).round() as u32).max(1));
                                let tw = tw.min(thumb_px);
                                let th = th.min(thumb_px);
                                let x0 = gap + c * (thumb_px + gap) + (thumb_px - tw) / 2;
                                let ly0 = (thumb_px - th) / 2;
                                let y0 = gap + row * (thumb_px + gap) + ly0;
                                for y in 0..th {
                                    let sy = ((y as f32 + 0.5) / k) as u32;
                                    for x in 0..tw {
                                        let sx = ((x as f32 + 0.5) / k) as u32;
                                        let s = ((sy.min(bm.height - 1) * bm.width + sx.min(bm.width - 1)) * 4) as usize;
                                        let d = (((ly0 + y) * w + x0 + x) * 4) as usize;
                                        band[d..d + 4].copy_from_slice(&bm.data[s..s + 4]);
                                    }
                                }
                                tiles.push(Tile { file, page, rect: [x0, y0, tw, th] });
                                placed += 1;
                                if placed.is_multiple_of(cols as usize) || placed == total as usize {
                                    if let Err(e) = png.rows(&band).and_then(|_| png.rows(&gap_buf)) {
                                        err = Some(e);
                                        return false;
                                    }
                                    fill(&mut band);
                                    rows_written += 1;
                                }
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
                if let Err(e) = r {
                    if !many || e.code == "broken_pipe" {
                        return Err(e.file(&plan.input.name));
                    }
                    fails.add(e.file(&plan.input.name), g.json);
                }
            }
            std::mem::take(&mut fails).finish()?;
            while rows_written < rows {
                png.rows(&band).and_then(|_| png.rows(&gap_buf))?;
                fill(&mut band);
                rows_written += 1;
            }
            let compressed = png.finish()?;
            let mut enc = png::Encoder::new(out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().map_err(|e| Fail::io(e.to_string()))?;
            wr.write_chunk(png::chunk::IDAT, &compressed).map_err(|e| Fail::io(e.to_string()))?;
            wr.finish().map_err(|e| Fail::io(e.to_string()))?;
            Ok(Sheet { path: path.clone(), width: w, height: h, columns: cols, tiles })
        })?)
    } else {
        for plan in &plans {
            let r = (|| -> Result<(), Fail> {
                let doc = plan.input.doc()?;
                let raster = raster_for(plan);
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

/// RGBA sheet rows into the same fast deflate stream as `png`'s Adaptive filter + Compression::Fast,
/// keeping only the compressed result instead of the whole raw sheet.
struct RowPng {
    compressor: fdeflate::Compressor<std::io::Cursor<Vec<u8>>>,
    prev: Vec<u8>,
    current: Vec<u8>,
    row_len: usize,
}

impl RowPng {
    fn new(row_len: usize) -> Result<Self, Fail> {
        Ok(Self {
            compressor: fdeflate::Compressor::new(std::io::Cursor::new(Vec::new())).map_err(|e| Fail::io(e.to_string()))?,
            prev: vec![0; row_len],
            current: vec![0; row_len + 1],
            row_len,
        })
    }

    fn rows(&mut self, data: &[u8]) -> Result<(), Fail> {
        for row in data.chunks_exact(self.row_len) {
            let kind = filter_choose(&self.prev, row);
            self.current[0] = kind;
            filter_apply(kind, &self.prev, row, &mut self.current[1..]);
            self.compressor.write_data(&self.current).map_err(|e| Fail::io(e.to_string()))?;
            self.prev.copy_from_slice(row);
        }
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, Fail> {
        Ok(self.compressor.finish().map_err(|e| Fail::io(e.to_string()))?.into_inner())
    }
}

#[inline]
fn abs8(v: u8) -> u64 {
    u64::from((v as i8).unsigned_abs())
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let pa = b.max(c) - c.min(b);
    let pb = a.max(c) - c.min(a);
    let pc = if (a < c) == (c < b) { pa.max(pb) - pa.min(pb) } else { 255 };
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

fn filter_choose(prev: &[u8], cur: &[u8]) -> u8 {
    let (mut up, mut sub, mut avg, mut paeth_cost) = (0u64, 0u64, 0u64, 0u64);
    let n = cur.len();
    let head = n.min(4);
    for i in 0..head {
        let x = cur[i];
        let b = prev[i];
        up += abs8(x.wrapping_sub(b));
        sub += abs8(x);
        avg += abs8(x.wrapping_sub(b / 2));
        paeth_cost += abs8(x.wrapping_sub(b));
    }
    if n > 4 {
        let m = n - 4;
        for (((&x, &a), &b), &c) in cur[4..].iter().zip(&cur[..m]).zip(&prev[4..]).zip(&prev[..m]) {
            up += abs8(x.wrapping_sub(b));
            sub += abs8(x.wrapping_sub(a));
            avg += abs8(x.wrapping_sub((((a as u16) + (b as u16)) / 2) as u8));
            paeth_cost += abs8(x.wrapping_sub(paeth(a, b, c)));
        }
    }
    let mut min_cost = u64::MAX;
    let mut best = 0u8;
    for (kind, cost) in [(2u8, up), (1, sub), (3, avg), (4, paeth_cost)] {
        if cost <= min_cost {
            min_cost = cost;
            best = kind;
            if cost == 0 {
                break;
            }
        }
    }
    best
}

fn filter_apply(kind: u8, prev: &[u8], cur: &[u8], out: &mut [u8]) {
    let n = cur.len();
    let head = n.min(4);
    for i in 0..head {
        let x = cur[i];
        out[i] = match kind {
            1 => x,
            2 | 4 => x.wrapping_sub(prev[i]),
            3 => x.wrapping_sub(prev[i] / 2),
            _ => x,
        };
    }
    if n <= 4 {
        return;
    }
    let m = n - 4;
    let out = &mut out[4..];
    let x = &cur[4..];
    let a = &cur[..m];
    let b = &prev[4..];
    let c = &prev[..m];
    match kind {
        1 => {
            for (o, (&x, &a)) in out.iter_mut().zip(x.iter().zip(a)) {
                *o = x.wrapping_sub(a);
            }
        }
        2 => {
            for (o, (&x, &b)) in out.iter_mut().zip(x.iter().zip(b)) {
                *o = x.wrapping_sub(b);
            }
        }
        3 => {
            for (o, ((&x, &a), &b)) in out.iter_mut().zip(x.iter().zip(a).zip(b)) {
                *o = x.wrapping_sub((((a as u16) + (b as u16)) / 2) as u8);
            }
        }
        _ => {
            for (o, (((&x, &a), &b), &c)) in out.iter_mut().zip(x.iter().zip(a).zip(b).zip(c)) {
                *o = x.wrapping_sub(paeth(a, b, c));
            }
        }
    }
}

/// Pages scaled into `tile`-pixel cells, `columns` wide, with a gap (non-PNG sheets).
fn contact_sheet(path: &str, pages: &[(String, usize, Bitmap)], columns: u32, tile: u32, back: [u8; 4], fmt: ImgFormat, quality: u8) -> Result<Sheet, Fail> {
    let gap = (tile / 16).max(4);
    let n = pages.len() as u32;
    let rows = n.div_ceil(columns).max(1);
    let cols = columns.min(n.max(1));
    let (w, h) = (cols * tile + (cols + 1) * gap, rows * tile + (rows + 1) * gap);
    let mut img = vec![0u8; (w * h * 4) as usize];
    for px in img.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&back);
    }
    let mut tiles = Vec::new();
    for (i, (file, page, bm)) in pages.iter().enumerate() {
        let (c, r) = (i as u32 % cols, i as u32 / cols);
        let k = (tile as f32 / bm.width.max(bm.height) as f32).min(1.0);
        let (tw, th) = (((bm.width as f32 * k).round() as u32).max(1), ((bm.height as f32 * k).round() as u32).max(1));
        let x0 = gap + c * (tile + gap) + (tile - tw.min(tile)) / 2;
        let y0 = gap + r * (tile + gap) + (tile - th.min(tile)) / 2;
        for y in 0..th.min(tile) {
            let sy = ((y as f32 + 0.5) / k) as u32;
            for x in 0..tw.min(tile) {
                let sx = ((x as f32 + 0.5) / k) as u32;
                let s = ((sy.min(bm.height - 1) * bm.width + sx.min(bm.width - 1)) * 4) as usize;
                let d = (((y0 + y) * w + x0 + x) * 4) as usize;
                img[d..d + 4].copy_from_slice(&bm.data[s..s + 4]);
            }
        }
        tiles.push(Tile { file: file.clone(), page: *page, rect: [x0, y0, tw.min(tile), th.min(tile)] });
    }
    let mut buf = Vec::new();
    encode(w, h, &img, fmt, quality, &mut buf)?;
    crate::write::write_file(path, &buf)?;
    Ok(Sheet { path: path.to_string(), width: w, height: h, columns: cols, tiles })
}
