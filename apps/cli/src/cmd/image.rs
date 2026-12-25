//! `image`: decode images (a camera RAW's embedded JPEG preview, JPEG, PNG or WebP) and encode them as
//! PNG, JPEG or WebP. `image info` reports what a file is; `image convert` decodes and re-encodes,
//! optionally scaled and turned upright.

use crate::Global;
use crate::out::{Fail, line, print_json, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_export::images::{PageImageFormat, decode_rgba, encode_rgba};
use reader_ops::edit::raw;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct ImageArgs {
    #[command(subcommand)]
    pub action: ImageAction,
}

#[derive(Subcommand, Debug)]
pub enum ImageAction {
    /// What an image is: format, pixel size, and for a camera RAW the camera, lens, exposure and raw sensor size.
    Info(InfoArgs),
    /// Decode an image and encode it as PNG, JPEG or WebP, optionally scaled.
    Convert(ConvertArgs),
}

#[derive(Args, Debug)]
pub struct InfoArgs {
    /// Image files: camera RAW (NEF, ARW, CR2, CR3, RAF, DNG, ORF, RW2, PEF...), JPEG, PNG or WebP.
    #[arg(required = true, value_name = "FILE")]
    pub files: Vec<String>,
}

#[derive(Args, Debug)]
pub struct ConvertArgs {
    /// Image file: camera RAW (NEF, ARW, CR2, CR3, RAF, DNG, ORF, RW2, PEF...), JPEG, PNG or WebP.
    pub file: String,
    /// Output path; the format comes from its extension (.png, .jpg/.jpeg, .webp) unless --format says otherwise.
    #[arg(short, long)]
    pub output: String,
    /// Output format (default: from the output's extension, else PNG).
    #[arg(long, value_enum)]
    pub format: Option<ImgFormat>,
    /// JPEG quality, 1-100.
    #[arg(long, default_value_t = 85)]
    pub quality: u8,
    /// Scale so the longer side is at most this many pixels.
    #[arg(long, value_name = "PX", conflicts_with = "scale")]
    pub max_size: Option<u32>,
    /// Scale by this factor (0.5 halves each side).
    #[arg(long)]
    pub scale: Option<f64>,
    /// Leave the pixels as stored instead of turning them upright by the EXIF orientation.
    #[arg(long)]
    pub no_rotate: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum ImgFormat {
    Png,
    #[value(alias = "jpg")]
    Jpeg,
    Webp,
}

impl ImgFormat {
    fn core(self) -> PageImageFormat {
        match self {
            ImgFormat::Png => PageImageFormat::Png,
            ImgFormat::Jpeg => PageImageFormat::Jpeg,
            ImgFormat::Webp => PageImageFormat::Webp,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Camera {
    #[serde(skip_serializing_if = "Option::is_none")]
    make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lens: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    iso: Option<u32>,
    /// Seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    exposure: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    f_number: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    focal_length: Option<f64>,
    orientation: u16,
}

#[derive(Serialize, JsonSchema)]
struct Raw {
    width: u32,
    height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    bits: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compression: Option<u16>,
}

/// `reader.image/1`
#[derive(Serialize, JsonSchema)]
pub struct ImageDoc {
    schema: String,
    file: String,
    format: String,
    width: u32,
    height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    dpi: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    camera: Option<Camera>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw: Option<Raw>,
}

/// `reader.image.convert/1`
#[derive(Serialize, JsonSchema)]
pub struct Converted {
    schema: String,
    file: String,
    output: String,
    format: String,
    width: u32,
    height: u32,
    bytes: usize,
    ms: f32,
}

pub fn image(a: &ImageArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        ImageAction::Info(x) => info(x, g),
        ImageAction::Convert(x) => convert(x, g),
    }
}

fn info(a: &InfoArgs, g: &Global) -> Result<(), Fail> {
    for f in &a.files {
        crate::confine::read(f)?;
        let bytes = std::fs::read(f).map_err(|e| Fail::io(format!("{f}: {e}")))?;
        let doc = describe(f, &bytes)?;
        if g.json {
            print_json(&doc)?;
        } else {
            let mut parts = vec![format!("{}: {}", doc.file, doc.format), format!("{}x{}", doc.width, doc.height)];
            if let Some(d) = doc.dpi {
                parts.push(format!("{:.0} dpi", d));
            }
            if let Some(c) = &doc.camera {
                if let Some(m) = c.model.as_ref().or(c.make.as_ref()) {
                    parts.push(m.clone());
                }
                if let Some(l) = &c.lens {
                    parts.push(l.clone());
                }
                if let Some(e) = c.exposure {
                    parts.push(if e < 1.0 { format!("1/{:.0}s", 1.0 / e) } else { format!("{e:.1}s") });
                }
                if let Some(n) = c.f_number {
                    parts.push(format!("f/{n:.1}"));
                }
                if let Some(fl) = c.focal_length {
                    parts.push(format!("{fl:.0}mm"));
                }
                if let Some(iso) = c.iso {
                    parts.push(format!("ISO {iso}"));
                }
            }
            if let Some(r) = &doc.raw {
                parts.push(format!("raw {}x{}{}", r.width, r.height, r.bits.map(|b| format!(" {b}-bit")).unwrap_or_default()));
            }
            line(parts.join(", "))?;
        }
    }
    Ok(())
}

fn describe(file: &str, bytes: &[u8]) -> Result<ImageDoc, Fail> {
    if raw::is_raw(bytes) {
        let n = raw::decode(bytes).map_err(|e| Fail::usage(format!("{file}: {e}")))?;
        let m = &n.meta;
        return Ok(ImageDoc {
            schema: schema("image"),
            file: file.to_string(),
            format: n.format.into(),
            width: n.width,
            height: n.height,
            dpi: n.dpi,
            camera: Some(Camera {
                make: m.make.clone(),
                model: m.model.clone(),
                lens: m.lens.clone(),
                date: m.date.clone(),
                iso: m.iso,
                exposure: m.exposure,
                f_number: m.f_number,
                focal_length: m.focal_length,
                orientation: m.orientation,
            }),
            raw: m.raw_width.zip(m.raw_height).map(|(w, h)| Raw { width: w, height: h, bits: m.raw_bits, compression: m.raw_compression }),
        });
    }
    let d = decode_rgba(bytes).map_err(|e| Fail::usage(format!("{file}: {e}")))?;
    Ok(ImageDoc { schema: schema("image"), file: file.to_string(), format: d.format.into(), width: d.width, height: d.height, dpi: None, camera: None, raw: None })
}

fn convert(a: &ConvertArgs, g: &Global) -> Result<(), Fail> {
    crate::confine::read(&a.file)?;
    let t0 = std::time::Instant::now();
    let bytes = std::fs::read(&a.file).map_err(|e| Fail::io(format!("{}: {e}", a.file)))?;
    let mut d = decode_rgba(&bytes).map_err(|e| Fail::usage(format!("{}: {e}", a.file)))?;
    if !a.no_rotate {
        let orientation = if raw::is_raw(&bytes) { raw::decode(&bytes).map(|n| n.meta.orientation).unwrap_or(1) } else { 1 };
        if orientation != 1 {
            let (w, h, rgba) = orient(d.width, d.height, &d.rgba, orientation);
            d.width = w;
            d.height = h;
            d.rgba = rgba;
        }
    }
    let (mut w, mut h) = (d.width, d.height);
    let factor = match (a.max_size, a.scale) {
        (Some(m), _) if m > 0 && w.max(h) > m => m as f64 / w.max(h) as f64,
        (_, Some(s)) if s > 0.0 && (s - 1.0).abs() > 1e-9 => s,
        _ => 1.0,
    };
    let mut rgba = d.rgba;
    if (factor - 1.0).abs() > 1e-9 {
        let nw = ((w as f64 * factor).round() as u32).max(1);
        let nh = ((h as f64 * factor).round() as u32).max(1);
        rgba = resize(w, h, &rgba, nw, nh);
        w = nw;
        h = nh;
    }
    let format = a.format.map(|f| f.core()).unwrap_or_else(|| format_from_path(&a.output));
    let encoded = encode_rgba(w, h, &rgba, format, a.quality).map_err(|e| Fail::usage(e.to_string()))?;
    if a.output == "-" {
        use std::io::Write as _;
        std::io::stdout().write_all(&encoded).map_err(|e| Fail::io(e.to_string()))?;
    } else {
        std::fs::write(&a.output, &encoded).map_err(|e| Fail::io(format!("{}: {e}", a.output)))?;
    }
    let rep = Converted {
        schema: schema("image.convert"),
        file: a.file.clone(),
        output: a.output.clone(),
        format: format.extension().into(),
        width: w,
        height: h,
        bytes: encoded.len(),
        ms: t0.elapsed().as_secs_f32() * 1000.0,
    };
    if g.json {
        print_json(&rep)
    } else {
        line(format!("{} -> {} ({}x{}, {} bytes, {:.0} ms)", rep.file, rep.output, rep.width, rep.height, rep.bytes, rep.ms))
    }
}

fn format_from_path(path: &str) -> PageImageFormat {
    let ext = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => PageImageFormat::Jpeg,
        "webp" => PageImageFormat::Webp,
        _ => PageImageFormat::Png,
    }
}

/// Turn RGBA pixels upright by the EXIF orientation (1 normal, 3 180, 6 90 CW, 8 270 CW).
fn orient(w: u32, h: u32, rgba: &[u8], orientation: u16) -> (u32, u32, Vec<u8>) {
    if !matches!(orientation, 3 | 6 | 8) || w == 0 || h == 0 {
        return (w, h, rgba.to_vec());
    }
    let (nw, nh) = if orientation == 3 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; rgba.len()];
    let (wu, hu) = (w as usize, h as usize);
    for y in 0..hu {
        for x in 0..wu {
            let (dx, dy) = match orientation {
                3 => (wu - 1 - x, hu - 1 - y),
                6 => (hu - 1 - y, x),
                _ => (y, wu - 1 - x),
            };
            let si = (y * wu + x) * 4;
            let di = (dy * nw as usize + dx) * 4;
            out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    (nw, nh, out)
}

/// Bilinear resize of straight-alpha RGBA8.
fn resize(w: u32, h: u32, rgba: &[u8], nw: u32, nh: u32) -> Vec<u8> {
    let (wu, hu, nwu, nhu) = (w as usize, h as usize, nw as usize, nh as usize);
    let mut out = vec![0u8; nwu * nhu * 4];
    let sx = wu as f64 / nwu as f64;
    let sy = hu as f64 / nhu as f64;
    for y in 0..nhu {
        let fy = ((y as f64 + 0.5) * sy - 0.5).clamp(0.0, hu as f64 - 1.0);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(hu - 1);
        let wy = fy - y0 as f64;
        for x in 0..nwu {
            let fx = ((x as f64 + 0.5) * sx - 0.5).clamp(0.0, wu as f64 - 1.0);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(wu - 1);
            let wx = fx - x0 as f64;
            let di = (y * nwu + x) * 4;
            for c in 0..4 {
                let p00 = rgba[(y0 * wu + x0) * 4 + c] as f64;
                let p10 = rgba[(y0 * wu + x1) * 4 + c] as f64;
                let p01 = rgba[(y1 * wu + x0) * 4 + c] as f64;
                let p11 = rgba[(y1 * wu + x1) * 4 + c] as f64;
                let v = (p00 * (1.0 - wx) + p10 * wx) * (1.0 - wy) + (p01 * (1.0 - wx) + p11 * wx) * wy;
                out[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}
