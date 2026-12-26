use crate::Global;
use crate::input::{Common, Input};
use crate::out::{Fail, line, par_map, print_json, schema};
use crate::write::InputPaths;
use clap::{Args, ValueEnum};
use reader_ops::inspect::{ExtractMode, ImageInfo, ImagePlacement, PixelData};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum ImageFormat {
    /// JPEG and JPEG 2000 as stored (no re-encoding); everything else as PNG.
    Original,
    /// Everything decoded to PNG (colour converted to RGB or gray, alpha from soft masks).
    Png,
}

#[derive(Args, Debug)]
pub struct ImagesArgs {
    #[command(flatten)]
    pub common: Common,
    /// Save each image (once, however often it is drawn) into this directory.
    #[arg(long, value_name = "DIR")]
    pub extract: Option<String>,
    /// Encoding of extracted images.
    #[arg(long, value_enum, default_value_t = ImageFormat::Original)]
    pub format: ImageFormat,
    /// List image objects from page resources without interpreting pages: faster, no placements or DPI.
    #[arg(long, conflicts_with = "extract")]
    pub no_placements: bool,
    /// Skip images smaller than this many pixels on their longer side (icons, rules, spacers).
    #[arg(long, default_value_t = 0, value_name = "PX")]
    pub min_size: u32,
}

#[derive(Serialize, JsonSchema)]
struct Image {
    #[serde(flatten)]
    info: ImageInfo,
    /// 1-based pages that draw it.
    pages: Vec<usize>,
    /// Where it was extracted to.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

/// `reader.images/1`
#[derive(Serialize, JsonSchema)]
pub struct ImagesDoc {
    schema: String,
    file: String,
    count: usize,
    images: Vec<Image>,
    /// Every time an image is drawn, in page order (absent with --no-placements).
    #[serde(skip_serializing_if = "Option::is_none")]
    placements: Option<Vec<ImagePlacement>>,
}

/// Encode 8-bit samples as PNG: 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA.
pub fn encode_png(w: u32, h: u32, channels: u8, data: &[u8], out: impl std::io::Write) -> Result<(), Fail> {
    let mut e = png::Encoder::new(out, w, h);
    e.set_color(match channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        _ => png::ColorType::Rgba,
    });
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let mut wr = e.write_header().map_err(|e| Fail::io(e.to_string()))?;
    wr.write_image_data(data).map_err(|e| Fail::io(e.to_string()))?;
    wr.finish().map_err(|e| Fail::io(e.to_string()))
}

fn stem(name: &str) -> String {
    if name == "-" {
        return "stdin".into();
    }
    std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "doc".into())
}

/// `12 0` -> `img12`, `12 3` -> `img12_3`; inline ids stay as they are.
fn file_id(id: &str) -> String {
    match id.split_once(' ') {
        Some((n, "0")) => format!("img{n}"),
        Some((n, g)) => format!("img{n}_{g}"),
        None => id.to_string(),
    }
}

pub fn run(a: &ImagesArgs, g: &Global) -> Result<(), Fail> {
    let files = a.common.inputs()?;
    if a.extract.is_some() {
        crate::write::OutputPaths::check_stems(&files, stem)?;
    }
    let inputs = a.extract.as_ref().map(|_| InputPaths::new(&files));
    crate::input::each_input(&files, a.common.password.get()?, g.json, |input| one(a, g, input, inputs.as_ref()))
}

fn one(a: &ImagesArgs, g: &Global, input: &Input, inputs: Option<&InputPaths>) -> Result<(), Fail> {
    let insp = input.inspector()?;
    let pages = a.common.pages(input)?;
    let big = |i: &ImageInfo| a.min_size == 0 || i.width.max(i.height) >= a.min_size;
    if a.no_placements {
        let images: Vec<Image> = insp.image_objects(&pages).into_iter().filter(|(i, _)| big(i)).map(|(info, pages)| Image { info, pages, path: None }).collect();
        return finish(a, g, input, images, None);
    }
    if let Some(dir) = &a.extract {
        if let Some(inputs) = inputs {
            inputs.check_export(dir)?;
        } else {
            crate::confine::write(dir)?;
        }
        std::fs::create_dir_all(dir).map_err(|e| Fail::io(format!("{dir}: {e}")))?;
    }
    let mode = a.extract.as_ref().map(|_| if a.format == ImageFormat::Png { ExtractMode::Decoded } else { ExtractMode::Original });
    let already = Mutex::new(HashSet::new());
    let prefix = stem(&input.name);
    let per = par_map(&pages, g.threads, |&p| -> Result<_, Fail> {
        let mut r = insp.page_images(p, mode, &already)?;
        let mut paths = Vec::new();
        for (id, px) in std::mem::take(&mut r.pixels) {
            if r.images.iter().any(|i| i.id == id && !big(i)) {
                continue;
            }
            let dir = a.extract.as_deref().unwrap_or(".");
            let (ext, bytes) = match px {
                PixelData::Encoded { bytes, ext } => (ext, bytes),
                PixelData::Raw { width, height, channels, data } => {
                    let mut v = Vec::new();
                    encode_png(width, height, channels, &data, &mut v)?;
                    ("png", v)
                }
            };
            let path = std::path::Path::new(dir).join(format!("{prefix}-{}.{ext}", file_id(&id))).to_string_lossy().into_owned();
            if let Some(inputs) = inputs {
                inputs.check_export(&path)?;
            }
            crate::write::write_file(&path, &bytes)?;
            paths.push((id, path));
        }
        Ok((r, paths))
    });
    let mut images: Vec<Image> = Vec::new();
    let mut index = std::collections::HashMap::new();
    let mut placements = Vec::new();
    for r in per {
        let (r, paths) = r?;
        for info in r.images {
            if !big(&info) {
                continue;
            }
            let i = *index.entry(info.id.clone()).or_insert_with(|| {
                images.push(Image { info, pages: vec![], path: None });
                images.len() - 1
            });
            let _ = i;
        }
        for (id, path) in paths {
            if let Some(&i) = index.get(&id) {
                images[i].path = Some(path);
            }
        }
        for pl in r.placements {
            if let Some(&i) = index.get(&pl.image) {
                if !images[i].pages.contains(&pl.page) {
                    images[i].pages.push(pl.page);
                }
                placements.push(pl);
            }
        }
    }
    finish(a, g, input, images, Some(placements))
}

fn finish(_a: &ImagesArgs, g: &Global, input: &Input, images: Vec<Image>, placements: Option<Vec<ImagePlacement>>) -> Result<(), Fail> {
    if g.json {
        return print_json(&ImagesDoc { schema: schema("images"), file: input.name.clone(), count: images.len(), images, placements });
    }
    for i in &images {
        let enc = i.info.filters.join("+");
        let pages = if i.pages.len() > 6 { format!("{} pages", i.pages.len()) } else { i.pages.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",") };
        let path = i.path.as_deref().map(|p| format!("  -> {p}")).unwrap_or_default();
        line(format!("{:<14} {:>5}x{:<5} {:<16} {:<12} {:>9} B  p.{pages}{path}", i.info.id, i.info.width, i.info.height, i.info.color_space.as_deref().unwrap_or("-"), if enc.is_empty() { "raw" } else { &enc }, i.info.encoded_bytes))?;
    }
    Ok(())
}
