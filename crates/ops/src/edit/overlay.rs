//! Overlay PDF export: old and new page renders blended into pages with a legend strip.

use crate::pdf::{Data, Dict, Obj, Ref, SaveMode, SaveOptions, StreamObj};
use crate::util::invalid;
use reader_core::compare::overlay::{try_composite_overlay, OverlayOptions};
use reader_core::{CancelToken, Document, PageTheme, RenderRequest, Result, Size};

/// What an overlay export produced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayExportReport {
    pub pages: usize,
    pub bytes: usize,
}

/// Height of the legend strip below each blended page, in points.
const LEGEND_H: f64 = 18.0;
/// Size of the legend's standard Helvetica text, in points.
const LEGEND_FONT: f64 = 7.5;

fn request(page: usize, scale: f32) -> RenderRequest {
    let mut req = RenderRequest::page(page, scale);
    // Always render on light paper: the overlay palette does its own inversion, so a dark
    // render would be inverted twice.
    req.theme = PageTheme::from_dark(false);
    req.background = [255, 255, 255, 255];
    req
}

/// ASCII-only text for the legend's standard font; control and non-ASCII characters become '?'.
fn legend_ascii(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' }).collect()
}

/// Escape a PDF literal string.
fn pdf_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Width of ASCII text in Helvetica at `size` points.
fn text_width(s: &str, size: f64) -> f64 {
    let sum: f64 = s.bytes().map(|c| super::stamp::standard_width(b"Helvetica", c).unwrap_or(556.0)).sum();
    sum * size / 1000.0
}

/// The legend bar at the bottom of a page: light/dark paper, swatches and labels.
fn legend_strip(pw: f64, dark: bool, name_a: &str, name_b: &str) -> String {
    let (bar, ink, red, blue, neutral) = if dark {
        (
            [30.0 / 255.0; 3],
            [228.0 / 255.0, 228.0 / 255.0, 231.0 / 255.0],
            [229.0 / 255.0, 72.0 / 255.0, 77.0 / 255.0],
            [59.0 / 255.0, 158.0 / 255.0, 1.0],
            [228.0 / 255.0, 228.0 / 255.0, 231.0 / 255.0],
        )
    } else {
        (
            [246.0 / 255.0; 3],
            [27.0 / 255.0, 29.0 / 255.0, 32.0 / 255.0],
            [217.0 / 255.0, 56.0 / 255.0, 58.0 / 255.0],
            [29.0 / 255.0, 111.0 / 255.0, 214.0 / 255.0],
            [27.0 / 255.0, 29.0 / 255.0, 32.0 / 255.0],
        )
    };
    let fmt = super::images::fmt;
    let mut out = String::new();
    out.push_str(&format!("q {} {} {} rg 0 0 {} {} re f Q\n", fmt(bar[0]), fmt(bar[1]), fmt(bar[2]), fmt(pw), fmt(LEGEND_H)));
    let entries = [
        (red, format!("Old: {}", legend_ascii(name_a))),
        (blue, format!("New: {}", legend_ascii(name_b))),
        (neutral, "Unchanged".to_string()),
    ];
    let mut x = 10.0;
    for (color, label) in entries {
        out.push_str(&format!("{} {} {} rg {} 5 8 8 re f\n", fmt(color[0]), fmt(color[1]), fmt(color[2]), fmt(x)));
        out.push_str(&format!(
            "BT /F1 {} Tf {} {} {} rg 1 0 0 1 {} 6.25 Tm ({}) Tj ET\n",
            fmt(LEGEND_FONT),
            fmt(ink[0]),
            fmt(ink[1]),
            fmt(ink[2]),
            fmt(x + 11.0),
            pdf_text(&label)
        ));
        x += 11.0 + text_width(&label, LEGEND_FONT) + 18.0;
    }
    out
}

fn image_xobject(doc: &mut crate::edit::EditDoc, out: &reader_core::Bitmap) -> Result<Ref> {
    let pixels = (out.width as usize).checked_mul(out.height as usize);
    let expected = pixels.and_then(|n| n.checked_mul(4));
    if expected != Some(out.data.len()) {
        return Err(invalid("overlay bitmap size mismatch"));
    }
    let rgb_len = pixels.and_then(|n| n.checked_mul(3)).ok_or_else(|| invalid("overlay bitmap exceeds maximum dimensions"))?;
    let mut rgb = Vec::with_capacity(rgb_len);
    for px in out.data.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    let deflated = crate::pdf::write::deflate(&rgb, 6);
    let mut dict = Dict::new();
    dict.set("Type", Obj::name(b"XObject"));
    dict.set("Subtype", Obj::name(b"Image"));
    dict.set("Width", Obj::Int(i64::from(out.width)));
    dict.set("Height", Obj::Int(i64::from(out.height)));
    dict.set("ColorSpace", Obj::name(b"DeviceRGB"));
    dict.set("BitsPerComponent", Obj::Int(8));
    dict.set("Filter", Obj::name(b"FlateDecode"));
    Ok(doc.add(Obj::Stream(Box::new(StreamObj { dict, data: Data::Bytes(deflated.into()) }))))
}

/// Export an overlay PDF of `a` (old, red) and `b` (new, blue) rendered at `dpi`.
pub fn export_overlay_pdf(a: &Document, b: &Document, dpi: f32, opts: &OverlayOptions, name_a: &str, name_b: &str) -> Result<Vec<u8>> {
    if !dpi.is_finite() {
        return Err(invalid("dpi must be finite"));
    }
    let desired = dpi.clamp(36.0, 600.0) / 72.0;
    let count = a.page_count().max(b.page_count());
    if count == 0 {
        return Err(invalid("no pages to overlay"));
    }
    let cancel = CancelToken::new();
    let fmt = super::images::fmt;
    let doc = super::images::new_document(count, |doc, i, parent| -> Result<Ref> {
        doc.relax(i);
        let default = Size::new(1.0, 1.0);
        let sa = if i < a.page_count() { a.page_size(i).unwrap_or(default) } else { default };
        let sb = if i < b.page_count() { b.page_size(i).unwrap_or(default) } else { default };
        let max_w_pt = sa.w.max(sb.w);
        let max_h_pt = sa.h.max(sb.h);
        let scale = RenderRequest::fitting_scale(Size::new(max_w_pt, max_h_pt), desired);
        let bmp_a = if i < a.page_count() { Some(a.render_complete(&request(i, scale), &cancel)?) } else { None };
        let bmp_b = if i < b.page_count() { Some(b.render_complete(&request(i, scale), &cancel)?) } else { None };
        let out = try_composite_overlay(bmp_a.as_ref(), bmp_b.as_ref(), scale, opts)?;
        let s = f64::from(scale);
        let pw = f64::from(out.width) / s;
        let ph = f64::from(out.height) / s;
        let img = image_xobject(doc, &out)?;
        let mut font = Dict::new();
        font.set("Type", Obj::name(b"Font"));
        font.set("Subtype", Obj::name(b"Type1"));
        font.set("BaseFont", Obj::name(b"Helvetica"));
        font.set("Encoding", Obj::name(b"WinAnsiEncoding"));
        let font_ref = doc.add(Obj::Dict(font));
        let mut content = String::new();
        content.push_str(&format!(
            "q {} 0 0 {} {} {} cm /Im0 Do Q\n",
            fmt(pw),
            fmt(ph),
            fmt(0.0),
            fmt(LEGEND_H)
        ));
        content.push_str(&legend_strip(pw, opts.dark, name_a, name_b));
        let contents = super::stamp::new_stream(doc, content.as_bytes());
        let mut xobjects = Dict::new();
        xobjects.set("Im0", img);
        let mut fonts = Dict::new();
        fonts.set("F1", font_ref);
        let mut res = Dict::new();
        res.set("XObject", Obj::Dict(xobjects));
        res.set("Font", Obj::Dict(fonts));
        let mut page = Dict::new();
        page.set("Type", Obj::name(b"Page"));
        page.set("Parent", parent);
        let total_h = (ph + LEGEND_H).clamp(LEGEND_H, 14400.0);
        let media = super::rect_obj([0.0, 0.0, pw, total_h]);
        page.set("MediaBox", media.clone());
        page.set("CropBox", media);
        page.set("Rotate", Obj::Int(0));
        page.set("Resources", Obj::Dict(res));
        page.set("Contents", Obj::Ref(contents));
        Ok(doc.add(Obj::Dict(page)))
    })?;
    doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() })
}
