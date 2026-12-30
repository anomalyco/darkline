//! Rectangles' fill (`/IC`): an outline-only one writes none and stays hollow; a filled one writes
//! it, draws it in its appearance and reads it back; and another app's filled rectangle keeps its
//! fill when it's moved (it came back hollow, its `/IC` dropped).

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::inspect::{Dest, Inspector};
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use std::sync::Arc;

/// One 300 x 400 page with another app's rectangle, blue around red (`/IC`), drawn so by its own
/// appearance; page space [41, 61, 139, 159].
fn doc() -> Vec<u8> {
    let ap = "0 0 1 RG 1 0 0 rg 2 w 1 1 98 98 re B";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R] >>".to_string(),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        "<< /Type /Annot /Subtype /Square /Rect [40 240 140 340] /C [0 0 1] /IC [1 0 0] /BS << /W 2 >> /F 4 /P 3 0 R /AP << /N 6 0 R >> >>".to_string(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n{ap}\nendstream", ap.len()),
    ];
    pdf(&objs)
}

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

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

/// The pixel at page point `p` (top-left origin) of the saved document, drawn at scale 1.
fn pixel(d: &EditDoc, p: [u32; 2]) -> [u8; 3] {
    let doc = Document::from_bytes(d.to_bytes(&SaveOptions::default()).unwrap(), None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let i = ((p[1] * b.width + p[0]) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn red(c: [u8; 3]) -> bool {
    c[0] > 200 && c[1] < 80 && c[2] < 80
}

fn white(c: [u8; 3]) -> bool {
    c.iter().all(|v| *v > 240)
}

/// The rectangle whose left edge is at `x` (page space), and its top at `y`.
fn square_at(d: &EditDoc, x: f64, y: f64) -> annots::PageAnnot {
    let near = |r: &[f64; 4]| (r[0] - x).abs() < 2.0 && (r[1] - y).abs() < 2.0;
    annots::list(d, 0).unwrap().into_iter().find(|a| matches!(a.markup.as_ref().map(|m| &m.shape), Some(Shape::Square(r)) if near(r))).unwrap()
}

#[test]
fn a_rectangle_is_filled_only_with_a_fill_colour() {
    let mut d = open(&doc());
    // Another app's: its fill read.
    assert_eq!(square_at(&d, 41.0, 61.0).markup.unwrap().fill_color, Some([1.0, 0.0, 0.0]));
    let add = |d: &mut EditDoc, rect: [f64; 4], fill_color: Option<[f64; 3]>| {
        let (id, date) = annots::stamp();
        let markup = Markup { shape: Shape::Square(rect), color: [0.0, 0.0, 1.0], width: 2.0, fill_color, ..Markup::default() };
        d.apply(Op::AddMarkup { page: 0, markup, id, date }).unwrap();
    };
    add(&mut d, [160.0, 40.0, 260.0, 140.0], None);
    add(&mut d, [160.0, 200.0, 260.0, 300.0], Some([1.0, 0.0, 0.0]));
    let hollow = square_at(&d, 160.0, 40.0);
    assert!(d.get_dict(hollow.annot).unwrap().get(b"IC").is_none());
    assert_eq!(hollow.markup.unwrap().fill_color, None);
    assert!(white(pixel(&d, [210, 90])), "an outline-only rectangle is filled");
    let filled = square_at(&d, 160.0, 200.0);
    assert!(d.get_dict(filled.annot).unwrap().get(b"IC").is_some());
    let m = filled.markup.unwrap();
    assert_eq!(m.fill_color, Some([1.0, 0.0, 0.0]));
    assert!(red(pixel(&d, [210, 250])), "a filled rectangle isn't filled");
    // Its fill cleared: hollow again, in one edit.
    d.apply(Op::EditMarkup { page: 0, annot: filled.annot, markup: Markup { fill_color: None, ..m }, date: annots::stamp().1 }).unwrap();
    assert!(d.get_dict(filled.annot).unwrap().get(b"IC").is_none());
    assert!(white(pixel(&d, [210, 250])), "a cleared fill still draws");
}

#[test]
fn a_filled_rectangle_moved_stays_filled() {
    let mut d = open(&doc());
    let a = square_at(&d, 41.0, 61.0);
    let m = a.markup.unwrap();
    let shape = m.shape.shifted([0.0, 180.0]).unwrap();
    d.apply(Op::EditMarkup { page: 0, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 }).unwrap();
    assert!(d.get_dict(a.annot).unwrap().get(b"IC").is_some(), "its /IC was dropped");
    assert!(red(pixel(&d, [90, 290])), "moved, it came back hollow");
    assert!(white(pixel(&d, [90, 110])), "it's still drawn where it was");
}

#[test]
fn placed_drawn_signature_preserves_selected_ink_colour() {
    let mut d = open(&doc());
    let blue_rgb = [0.0, 0x69 as f32 / 255.0, 0xdb as f32 / 255.0];
    let black_rgb = [0x1e as f32 / 255.0, 0x21 as f32 / 255.0, 0x21 as f32 / 255.0];
    let strokes = vec![vec![[10.0, 20.0], [110.0, 20.0]]];

    let sig_blue = reader_ops::edit::sign::drawn(&strokes, 4.0, blue_rgb).unwrap();
    let (id1, date1) = annots::stamp();
    d.apply(Op::AddSignature { page: 0, rect: [40.0, 260.0, 240.0, 310.0], sig: sig_blue, id: id1, date: date1 }).unwrap();

    let sig_black = reader_ops::edit::sign::drawn(&strokes, 4.0, black_rgb).unwrap();
    let (id2, date2) = annots::stamp();
    d.apply(Op::AddSignature { page: 0, rect: [40.0, 320.0, 240.0, 370.0], sig: sig_black, id: id2, date: date2 }).unwrap();

    let saved = Document::from_bytes(d.to_bytes(&SaveOptions::default()).unwrap(), None).unwrap();
    let b = saved.render(&RenderRequest::page(0, 2.0), &CancelToken::new()).unwrap();

    let scan_band = |y0: u32, y1: u32| {
        let mut bluest = [0u8; 3];
        let mut best_delta = i32::MIN;
        let mut darkest = [255u8; 3];
        let mut best_luma = u32::MAX;
        for y in (y0 * 2)..(y1 * 2) {
            for x in (40 * 2)..(240 * 2) {
                let i = ((y * b.width + x) * 4) as usize;
                let px = [b.data[i], b.data[i + 1], b.data[i + 2]];
                if px[0] > 235 && px[1] > 235 && px[2] > 235 {
                    continue;
                }
                let delta = i32::from(px[2]) - i32::from(px[0]);
                if delta > best_delta {
                    best_delta = delta;
                    bluest = px;
                }
                let luma = u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
                if luma < best_luma {
                    best_luma = luma;
                    darkest = px;
                }
            }
        }
        (darkest, bluest)
    };

    let (_, blue_px) = scan_band(260, 310);
    assert!(blue_px[2] >= 180 && blue_px[0] <= 40 && i32::from(blue_px[2]) - i32::from(blue_px[0]) >= 150, "placed blue signature rendered as {blue_px:?}");

    let (black_px, _) = scan_band(320, 370);
    assert!(black_px[0] <= 60 && (i32::from(black_px[2]) - i32::from(black_px[0])).abs() <= 15, "placed black signature rendered as {black_px:?}");
}

#[test]
fn oversized_png_import_returns_an_error() {
    for (w, h, color) in [
        (65535, 65535, png::ColorType::Rgba),
        (8192, 8193, png::ColorType::Rgba),
        (8192, 8193, png::ColorType::GrayscaleAlpha),
    ] {
        let mut bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut bytes, w, h);
            enc.set_color(color);
            enc.set_depth(png::BitDepth::Eight);
            // One pixel's compressed scanline, not the enormous image the valid header declares.
            let mut w = enc.write_header().unwrap();
            w.write_chunk(png::chunk::IDAT, b"\x78\x9c\x63\x60\x00\x02\x00\x00\x05\x00\x01").unwrap();
        }
        let input = edit::ImageInput { name: "oversized.png".into(), bytes };
        if color == png::ColorType::Rgba {
            let err = edit::images_to_pdf(std::slice::from_ref(&input), edit::PageSize::Natural).err().expect("oversized PNG accepted");
            assert!(err.to_string().contains("image too large"), "{err}");
        }
        let err = edit::sign::image(&input.name, &input.bytes).expect_err("oversized signature accepted");
        assert!(err.to_string().contains("image too large"), "{err}");
    }

    // An ordinary PNG still imports losslessly, including its transparent pixel.
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 2, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&[255, 0, 0, 255, 0, 0, 255, 0]).unwrap();
    }
    let d = edit::images_to_pdf(&[edit::ImageInput { name: "small.png".into(), bytes }], edit::PageSize::Fit { dpi: Some(72.0) }).unwrap();
    assert!(red(pixel(&d, [0, 0])));
    assert!(white(pixel(&d, [1, 0])));
}

#[test]
fn free_text_font_family_round_trips_and_changes_layout() {
    use reader_ops::edit::{FontSpec, StandardFont};
    use reader_ops::pdf::Obj;

    let times = FontSpec::Standard(StandardFont::TimesRoman);
    let courier = FontSpec::Standard(StandardFont::Courier);
    // Inherited resources, a subset in a nested form, and a second style of the first family.
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] /Resources << /Font << /A << /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >> >> /XObject << /X 4 0 R >> >> >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /Font << /B << /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+Courier-Bold >> /C << /Type /Font /Subtype /Type1 /BaseFont /Times-Italic >> >> >> /Length 0 >>\nstream\n\nendstream".into(),
    ]);
    assert_eq!(annots::page_font_families(&open(&source), 0), [Some(times.clone()), Some(courier.clone())]);

    // The same narrow letters have progressively longer advances in these three families.
    let text = "iiiiiiiiii";
    let metrics = [None, Some(&times), Some(&courier)].map(|font| {
        let preview = annots::text_box_preview_with_font(text, [0.0, 0.0, 250.0, 40.0], 26.0, font).unwrap();
        assert!(!preview.glyphs.is_empty());
        let fit = annots::text_box_fit_with_font(text, [0.0, 0.0, 54.0, 36.0], 26.0, font).unwrap();
        (preview.width, fit)
    });
    for pair in metrics.windows(2) {
        assert!(pair[0].0 < pair[1].0 && pair[0].1 > pair[1].1, "{metrics:?}");
    }

    let mut fonts = vec![(times, "/TiRo "), (courier, "/Cour ")];
    if std::env::var_os("READER_TEST_SYSTEM_FONTS").is_some()
        && let Some(font) = ["Georgia", "Arial"].map(|name| FontSpec::System(name.into())).into_iter().find(annots::text_box_font_available)
    {
        fonts.push((font, "/Helv "));
    }
    let mut d = open(&edit::blank_pdf(300.0, 400.0));
    for (i, (font, _)) in fonts.iter().enumerate() {
        let y = 20.0 + 50.0 * i as f64;
        let shape = Shape::FreeText { rect: [20.0, y, 280.0, y + 35.0], size: 20.0, align: None, border_color: None, fill_color: None, font: Some(font.clone()), fit: false };
        let markup = Markup { shape, contents: Some("Visible ink".into()), ..Markup::default() };
        let (id, date) = annots::stamp();
        d.apply(Op::AddMarkup { page: 0, markup, id, date }).unwrap();
    }
    let bytes = d.to_bytes(&SaveOptions::default()).unwrap();
    let saved = open(&bytes);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let pixels = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let boxes = annots::list(&saved, 0).unwrap();
    assert_eq!(boxes.len(), fonts.len());
    for (i, (a, (expected, resource))) in boxes.into_iter().zip(fonts).enumerate() {
        let Shape::FreeText { font, .. } = a.markup.unwrap().shape else { panic!() };
        assert_eq!(font.as_ref(), Some(&expected));
        let dict = saved.get_dict(a.annot).unwrap();
        assert!(matches!(dict.get(b"DA"), Some(Obj::Str(da)) if da.starts_with(resource.as_bytes())));
        if matches!(expected, FontSpec::System(_)) {
            assert!(dict.has(b"ReaderFontFamily"));
            let ap = saved.dget(&dict, b"AP").unwrap();
            let normal = saved.dget(ap.as_dict().unwrap(), b"N").unwrap();
            let res = saved.dget(normal.as_dict().unwrap(), b"Resources").unwrap();
            let faces = saved.dget(res.as_dict().unwrap(), b"Font").unwrap();
            assert!(faces.as_dict().unwrap().iter().any(|(_, face)| saved.resolve(face).as_dict().is_some_and(|f| f.name(b"Subtype") == Some(b"Type0"))));
        } else {
            assert!(!dict.has(b"ReaderFontFamily"));
        }
        let row = pixels.width as usize * 4;
        let y = 20 + 50 * i;
        assert!(pixels.data[y * row..(y + 35) * row].as_chunks::<4>().0.iter().any(|p| p[0] < 160));
    }
}

/// A page's fonts are read once through a resource dictionary that names itself through a form
/// written straight into it (a broken file): the walk ends (it went round for ever).
#[test]
fn page_fonts_end_on_a_resource_cycle() {
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Resources 4 0 R >>".into(),
        "<< /Font << /A << /Type /Font /Subtype /Type1 /BaseFont /Courier >> >> /XObject << /F << /Subtype /Form /Resources 4 0 R >> >> >>".into(),
    ]);
    assert_eq!(annots::page_font_families(&open(&source), 0), [Some(reader_ops::edit::FontSpec::Standard(reader_ops::edit::StandardFont::Courier))]);
}

/// A text box set in a system family keeps it by name (`/ReaderFontFamily`); opened where that
/// family isn't installed (another computer, the browser build), it's set in its `/DA` font and
/// can still be moved (moving it failed: no font family of that name here).
#[test]
fn free_text_family_missing_here_falls_back_to_its_da_font() {
    use reader_ops::edit::{FontSpec, StandardFont};

    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>".into(),
        "<< /Type /Annot /Subtype /FreeText /Rect [20 300 200 330] /Contents (Words) /DA (/TiRo 12.00 Tf 0 0 0 rg) /ReaderFontFamily (No Such Family Here) /NM (reader-1) /P 3 0 R >>".into(),
    ]);
    let mut d = open(&source);
    let a = annots::list(&d, 0).unwrap().pop().unwrap();
    let mut m = a.markup.clone().unwrap();
    let Shape::FreeText { rect, font, .. } = &mut m.shape else { panic!() };
    assert_eq!(*font, Some(FontSpec::Standard(StandardFont::TimesRoman)));
    rect[0] += 10.0;
    rect[2] += 10.0;
    d.apply(Op::EditMarkup { page: 0, annot: a.annot, markup: m, date: annots::stamp().1 }).unwrap();
}

/// A page turned again after a page was deleted keeps its text box where it shows. The turn was
/// kept on the page list, not on the page, so the box read in the page's earlier frame
/// (at [40 120 160 150] on a page turned back upright) while the saved file had it at [140 250 ..].
#[test]
fn a_page_turned_after_a_delete_keeps_its_text_box_in_place() {
    use reader_ops::edit::{AssembleOptions, PageGeom, Pick};

    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
    ]);
    let mut d = open(&source);
    d.apply(Op::Rotate { pages: vec![0], degrees: 180, absolute: false }).unwrap();
    let shape = Shape::FreeText { rect: [40.0, 120.0, 160.0, 150.0], size: 12.0, align: None, border_color: None, fill_color: None, font: None, fit: true };
    let markup = Markup { shape, contents: Some("Received with thanks".into()), ..Markup::default() };
    let (id, date) = annots::stamp();
    d.apply(Op::AddMarkup { page: 0, markup, id, date }).unwrap();
    d.apply(Op::SetPages { picks: vec![Pick { source: 0, page: 0, rotate: 0 }], options: AssembleOptions::default() }).unwrap();
    d.apply(Op::Rotate { pages: vec![0], degrees: 180, absolute: false }).unwrap();
    assert_eq!(PageGeom::of(&d, d.page(0).unwrap()).rotate, 0);
    let saved = open(&d.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).unwrap());
    let rect = |d: &EditDoc| annots::list(d, 0).unwrap().pop().unwrap().rect.map(f64::round);
    assert_eq!(rect(&saved), [140.0, 250.0, 260.0, 280.0]);
    assert_eq!(rect(&d), rect(&saved), "the live document reads the box in another place than the saved file");
}

#[test]
fn text_style_sampling_round_trip() {
    use reader_ops::edit::{FontSpec, StandardFont, text};

    let content = concat!(
        "BT 0.1 0.2 0.7 rg /TB 18 Tf 1 0 0 1 30 340 Tm (Heading) Tj ET\n",
        "BT 0 0 0 rg /HR 12 Tf 1 0 0 1 30 280 Tm (Normal ) Tj /HI 12 Tf (Italic) Tj ET\n",
        "BT 3 Tr /HR 24 Tf 1 0 0 1 30 340 Tm (HiddenOCR) Tj ET\n",
        "BT 7 Tr /HR 24 Tf 1 0 0 1 30 320 Tm (ClipOnly) Tj ET\n",
    );
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources << /Font << /TB 5 0 R /HR 6 0 R /HI 7 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>".into(),
    ]);
    let mut d = open(&source);

    // Invisible 3 Tr / 7 Tr text is skipped; Heading samples Times-Bold 18 pt blue.
    let spans = text::page_styles(&d, 0).unwrap();
    assert_eq!(spans.len(), 3, "{spans:?}");
    let heading = spans.iter().find(|s| (s.style.size - 18.0).abs() < 0.1).unwrap();
    assert_eq!(heading.style.font, Some(FontSpec::Standard(StandardFont::TimesBold)));
    assert!(heading.style.bold && !heading.style.italic);
    let hc = heading.style.color.expect("device RGB heading colour");
    assert!((hc[0] - 0.1).abs() < 0.01 && (hc[2] - 0.7).abs() < 0.01);

    // Inline font switch on the second line keeps distinct regular and italic styles.
    let italic = spans.iter().find(|s| s.style.italic).unwrap();
    assert_eq!(italic.style.font, Some(FontSpec::Standard(StandardFont::HelveticaOblique)));
    assert_eq!(italic.style.size, 12.0);
    let mid = [(italic.rect[0] + italic.rect[2]) / 2.0, (italic.rect[1] + italic.rect[3]) / 2.0];
    assert_eq!(text::sample_style_at(&d, 0, mid).unwrap().unwrap().style.font, Some(FontSpec::Standard(StandardFont::HelveticaOblique)));

    // A FreeText annotation is sampled ahead of page text underneath it.
    let (id, date) = annots::stamp();
    let box_shape = Shape::FreeText {
        rect: [30.0, 180.0, 200.0, 210.0],
        size: 14.0,
        align: None,
        border_color: None,
        fill_color: None,
        font: Some(FontSpec::Standard(StandardFont::CourierBold)),
        fit: false,
    };
    d.apply(Op::AddMarkup { page: 0, markup: Markup { shape: box_shape, color: [0.6, 0.1, 0.1], contents: Some("Callout".into()), ..Markup::default() }, id, date }).unwrap();
    let box_sample = text::sample_style_at(&d, 0, [60.0, 192.0]).unwrap().unwrap();
    assert_eq!(box_sample.style.font, Some(FontSpec::Standard(StandardFont::CourierBold)));
    assert_eq!(box_sample.style.size, 14.0);
    assert!(box_sample.style.bold);
    assert!((box_sample.style.color.expect("FreeText colour")[0] - 0.6).abs() < 0.01);

    // Multi-byte UTF-8 system family names must never panic during suffix stripping.
    let _ = annots::text_box_font_available(&FontSpec::System("メイリオ".into()));

    // Opt-in system font check: styled bold system family embeds and round-trips cleanly.
    if std::env::var_os("READER_TEST_SYSTEM_FONTS").is_some()
        && let Some(bold_sys) = ["Georgia Bold", "Arial Bold"].map(|n| FontSpec::System(n.into())).into_iter().find(annots::text_box_font_available)
    {
        let (id, date) = annots::stamp();
        let shape = Shape::FreeText { rect: [30.0, 230.0, 240.0, 265.0], size: 16.0, align: None, border_color: None, fill_color: None, font: Some(bold_sys.clone()), fit: false };
        d.apply(Op::AddMarkup { page: 0, markup: Markup { shape, color: [0.2, 0.3, 0.4], contents: Some("Bold system".into()), ..Markup::default() }, id, date }).unwrap();
        let bytes = d.to_bytes(&SaveOptions::default()).unwrap();
        let reopened = open(&bytes);
        let sampled = text::sample_style_at(&reopened, 0, [60.0, 245.0]).unwrap().unwrap();
        assert_eq!(sampled.style.font.as_ref(), Some(&bold_sys));
        assert!(sampled.style.bold);
    }
}

/// Style sampling walks Form XObjects iteratively: a broken self-referencing form ends cleanly,
/// while a valid form placed twice on the page is sampled at both placements.
#[test]
fn page_styles_end_on_a_form_cycle_and_sample_reused_forms() {
    use reader_ops::edit::{FontSpec, StandardFont, text};

    let page_stream = "q 1 0 0 1 20 300 cm /Box Do Q\nq 1 0 0 1 20 200 cm /Box Do Q\nq 1 0 0 1 20 100 cm /Loop Do Q\n";
    let reused_form = "BT /C 14 Tf 0 0 Td (Placed) Tj ET\n";
    let cyclic_form = "BT /T 16 Tf 0 0 Td (Looped) Tj ET\n/Loop Do\n";
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources 5 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{page_stream}\nendstream", page_stream.len()),
        "<< /Font << /C 6 0 R /T 7 0 R >> /XObject << /Box 8 0 R /Loop 9 0 R >> >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier-Bold /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Italic /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 120 30] /Resources 5 0 R /Length {} >>\nstream\n{reused_form}\nendstream", reused_form.len()),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 120 30] /Resources 5 0 R /Length {} >>\nstream\n{cyclic_form}\nendstream", cyclic_form.len()),
    ]);
    let spans = text::page_styles(&open(&source), 0).unwrap();
    let placed: Vec<_> = spans.iter().filter(|s| s.style.font == Some(FontSpec::Standard(StandardFont::CourierBold))).collect();
    let looped: Vec<_> = spans.iter().filter(|s| s.style.font == Some(FontSpec::Standard(StandardFont::TimesItalic))).collect();
    assert_eq!(placed.len(), 2, "reused form should sample at both placements: {spans:?}");
    assert!((placed[0].rect[1] - placed[1].rect[1]).abs() > 50.0);
    assert_eq!(looped.len(), 1, "cyclic form should terminate after one visit: {spans:?}");
}

#[test]
fn page_styles_resolve_named_color_spaces_and_bound_form_dags() {
    use reader_ops::edit::text;

    // ICCBased RGB, Type 2 Separation, and an unresolvable Lab space (must yield None, not black).
    let content = concat!(
        "BT /CsIcc cs 0.2 0.4 0.8 scn /H 10 Tf 1 0 0 1 20 300 Tm (Icc) Tj ET\n",
        "BT /CsSep cs 0.5 scn /H 14 Tf 1 0 0 1 20 240 Tm (Sep) Tj ET\n",
        "BT /CsLab cs 50 10 -20 scn /H 18 Tf 1 0 0 1 20 180 Tm (Lab) Tj ET\n",
    );
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources << /Font << /H 5 0 R >> /ColorSpace << /CsIcc [/ICCBased 6 0 R] /CsSep [/Separation /Spot /DeviceRGB 7 0 R] /CsLab [/Lab << /WhitePoint [0.95 1 1.09] >>] >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /N 3 /Length 0 >>\nstream\n\nendstream".into(),
        "<< /FunctionType 2 /Domain [0 1] /C0 [1 1 1] /C1 [0 0.2 0.6] /N 1 >>".into(),
    ]);
    let spans = text::page_styles(&open(&source), 0).unwrap();
    let icc = spans.iter().find(|s| (s.style.size - 10.0).abs() < 0.1).unwrap().style.color.expect("ICCBased RGB");
    assert!((icc[0] - 0.2).abs() < 0.01 && (icc[1] - 0.4).abs() < 0.01 && (icc[2] - 0.8).abs() < 0.01, "{icc:?}");
    let sep = spans.iter().find(|s| (s.style.size - 14.0).abs() < 0.1).unwrap().style.color.expect("Separation Type 2");
    assert!((sep[0] - 0.5).abs() < 0.01 && (sep[1] - 0.6).abs() < 0.01 && (sep[2] - 0.8).abs() < 0.01, "{sep:?}");
    let lab = spans.iter().find(|s| (s.style.size - 18.0).abs() < 0.1).unwrap();
    assert_eq!(lab.style.color, None, "unresolvable colour space must not silently sample as black");

    // 30-level diamond DAG of Form XObjects (2^30 paths, no cycles) stays bounded and finishes fast.
    const LEVELS: usize = 30;
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources 5 0 R >>".into(),
        "<< /Length 7 >>\nstream\n/F0 Do\n\nendstream".into(),
        String::new(), // 5: resources
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    let mut xobj_entries = String::new();
    for i in 0..=LEVELS {
        let obj_num = 7 + i;
        xobj_entries.push_str(&format!("/F{i} {obj_num} 0 R "));
        let body = if i == LEVELS {
            "BT /H 12 Tf 0 0 Td (Leaf) Tj ET\n".to_string()
        } else {
            format!("/F{} Do /F{} Do\n", i + 1, i + 1)
        };
        objs.push(format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources 5 0 R /Length {} >>\nstream\n{body}\nendstream", body.len()));
    }
    objs[4] = format!("<< /Font << /H 6 0 R >> /XObject << {xobj_entries}>> >>");
    let dag_spans = text::page_styles(&open(&pdf(&objs)), 0).unwrap();
    assert!(!dag_spans.is_empty() && dag_spans.len() <= 8_192, "unexpected span count: {}", dag_spans.len());
}

#[test]
fn shape_extent_and_resize_on_rotated_pages_with_undo_redo() {
    assert_eq!(Shape::Ink(vec![]).extent(), None);
    assert_eq!(Shape::Ink(vec![vec![]]).extent(), None);
    assert_eq!(Shape::Polygon(vec![]).extent(), None);
    assert_eq!(Shape::Ink(vec![vec![[10.0, f64::NAN], [20.0, 30.0]]]).extent(), None);
    assert_eq!(Shape::Square([0.0, 0.0, f64::INFINITY, 10.0]).extent(), None);
    assert_eq!(Shape::Note([10.0, 20.0]).extent(), None);
    assert_eq!(Shape::PressureInk(vec![vec![[5.0, 15.0, 0.5], [25.0, 10.0, 0.9]]]).extent(), Some([5.0, 10.0, 25.0, 15.0]));

    let near = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.05);
    for rot in [0, 90, 180, 270] {
        let source = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /Rotate {rot} >>"),
        ]);
        let mut d = open(&source);
        let shapes = [
            Shape::Square([40.0, 50.0, 120.0, 110.0]),
            Shape::Circle([40.0, 50.0, 120.0, 110.0]),
            Shape::Ink(vec![vec![[40.0, 50.0], [80.0, 110.0], [120.0, 70.0]]]),
        ];
        for shape in shapes {
            let (id, date) = annots::stamp();
            let markup = Markup { shape: shape.clone(), color: [0.1, 0.2, 0.8], width: 3.0, ..Markup::default() };
            d.apply(Op::AddMarkup { page: 0, markup, id, date }).unwrap();
            let added = annots::list(&d, 0).unwrap().pop().unwrap();
            let m = added.markup.clone().unwrap();
            let from = m.shape.extent().unwrap();
            let to = [30.0, 50.0, 170.0, 150.0];
            let resized = m.shape.fitted(from, to).unwrap();
            let before_len = d.history().len();
            d.apply(Op::EditMarkup { page: 0, annot: added.annot, markup: Markup { shape: resized, ..m.clone() }, date: annots::stamp().1 }).unwrap();
            assert_eq!(d.history().len(), before_len + 1);

            let saved = open(&d.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).unwrap());
            let back = annots::list(&saved, 0).unwrap().pop().unwrap().markup.unwrap();
            assert!(near(back.shape.extent().unwrap(), to), "rot={rot}: got {:?}, want {to:?}", back.shape.extent());
            assert!((back.width - 3.0).abs() < 1e-6, "rot={rot}: line width changed to {}", back.width);

            d.undo().unwrap();
            let undone = annots::list(&d, 0).unwrap().pop().unwrap().markup.unwrap();
            assert!(near(undone.shape.extent().unwrap(), from), "rot={rot}: undo got {:?}", undone.shape.extent());

            d.redo().unwrap();
            let redone = annots::list(&d, 0).unwrap().pop().unwrap().markup.unwrap();
            assert!(near(redone.shape.extent().unwrap(), to), "rot={rot}: redo got {:?}", redone.shape.extent());
        }
    }
}

#[test]
fn warmed_page_keys_track_indirect_annots_without_touching_other_pages() {
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots 6 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "[7 0 R]".into(),
        "<< /Type /Annot /Subtype /Square /Rect [20 200 100 280] /C [0 0 1] /BS << /W 2 >> /F 4 /P 3 0 R >>".into(),
    ]);
    let mut d = open(&source);
    let (k0, c0) = (d.page_keys(), d.content_keys());
    d.clone().warm_keys();
    assert_eq!(d.page_keys(), k0);
    assert_eq!(d.content_keys(), c0);

    let a = annots::list(&d, 0).unwrap().pop().unwrap();
    let m = a.markup.unwrap();
    let from = m.shape.extent().unwrap();
    let resized = m.shape.fitted(from, [21.0, 121.0, 141.0, 221.0]).unwrap();
    d.apply(Op::EditMarkup { page: 0, annot: a.annot, markup: Markup { shape: resized, ..m }, date: annots::stamp().1 }).unwrap();

    let (k1, c1) = (d.page_keys(), d.content_keys());
    assert_ne!(k1[0], k0[0], "edited annotation inside indirect /Annots must change page 0 key");
    assert_eq!(k1[1], k0[1], "unedited page 1 key must stay unchanged");
    assert_eq!(c1, c0, "annotation-only edit must not change content keys");

    d.undo().unwrap();
    assert_eq!(d.page_keys(), k0);
    assert_eq!(d.content_keys(), c0);
}

#[test]
fn styled_edit_text_and_rect_sampling_round_trip() {
    use reader_ops::edit::{FontSpec, StandardFont, text};

    let content = concat!(
        "BT 0.1 0.2 0.7 rg /TB 18 Tf 1 0 0 1 30 340 Tm (Heading) Tj ET\n",
        "BT 0.2 0.5 0.1 rg /HR 12 Tf 1 0 0 1 30 280 Tm (Body line) Tj ET\n",
    );
    let source = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources << /Font << /TB 5 0 R /HR 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ]);
    let mut d = open(&source);

    // Rect sampling finds the dominant run intersecting a selection box.
    let runs = text::runs(&d, 0).unwrap();
    let heading_run = runs.iter().find(|r| r.text.contains("Heading")).unwrap();
    let rect_sample = text::sample_style_in_rect(&d, 0, heading_run.rect).unwrap().unwrap();
    assert_eq!(rect_sample.style.font, Some(FontSpec::Standard(StandardFont::TimesBold)));
    assert!((rect_sample.style.size - 18.0).abs() < 0.1);

    // Invalid size (including sub-0.5 pt and >2000 pt) or non-finite colour is rejected cleanly
    // without mutating the document.
    let body_idx = runs.iter().find(|r| r.text.contains("Body line")).unwrap().index;
    for bad_size in [0.0, -5.0, 0.00001, 2001.0, f64::NAN, f64::INFINITY] {
        assert!(d.apply(Op::EditText { page: 0, index: body_idx, text: "Body line".into(), font: None, size: Some(bad_size), color: None }).is_err(), "size {bad_size}");
    }
    assert!(d.apply(Op::EditText { page: 0, index: body_idx, text: "Body line".into(), font: None, size: None, color: Some([f64::NAN, 0.0, 0.0]) }).is_err());

    // Applying font + size with color: None preserves the target run's existing green fill colour.
    d.apply(Op::EditText {
        page: 0,
        index: body_idx,
        text: "Body line".into(),
        font: Some(FontSpec::Standard(StandardFont::TimesBold)),
        size: Some(18.0),
        color: None,
    })
    .unwrap();
    let styled_run = text::runs(&d, 0).unwrap().into_iter().find(|r| r.text.contains("Body line")).unwrap();
    assert_eq!(styled_run.font, "Times-Bold");
    assert!((styled_run.size - 18.0).abs() < 0.1);
    assert!((styled_run.color[1] - 0.5).abs() < 0.02, "target fill colour should be preserved when color is None: {:?}", styled_run.color);

    // Undo restores the original Helvetica 12 pt run.
    d.undo().unwrap();
    let undone = text::runs(&d, 0).unwrap();
    assert_eq!(undone[body_idx].font, "Helvetica");
    assert!((undone[body_idx].size - 12.0).abs() < 0.1);

    // Overriding only size (font: None) keeps the run's own font even if a FreeText box overlaps it.
    let (id, date) = annots::stamp();
    let overlay_box = Shape::FreeText {
        rect: undone[body_idx].rect,
        size: 14.0,
        align: None,
        border_color: None,
        fill_color: None,
        font: Some(FontSpec::Standard(StandardFont::CourierBold)),
        fit: false,
    };
    d.apply(Op::AddMarkup { page: 0, markup: Markup { shape: overlay_box, color: [0.9, 0.0, 0.0], contents: Some("Over".into()), ..Markup::default() }, id, date }).unwrap();
    d.apply(Op::EditText { page: 0, index: body_idx, text: "Body line".into(), font: None, size: Some(15.0), color: Some([0.1, 0.2, 0.7]) }).unwrap();
    let resized = text::runs(&d, 0).unwrap().into_iter().find(|r| r.text.contains("Body line")).unwrap();
    assert_eq!(resized.font, "Helvetica", "overlapping FreeText must not hijack run's own font");
    assert!((resized.size - 15.0).abs() < 0.1);
    assert!((resized.color[2] - 0.7).abs() < 0.02);

    // Save/reopen round-trip keeps the styled run and its order.
    let saved = d.to_bytes(&SaveOptions::default()).unwrap();
    let reopened = open(&saved);
    let r_runs = text::runs(&reopened, 0).unwrap();
    assert_eq!(r_runs[body_idx].text, "Body line");
    assert!((r_runs[body_idx].size - 15.0).abs() < 0.1);
    assert!((r_runs[body_idx].color[2] - 0.7).abs() < 0.02);

    // Rotated pages keep styled text upright in user space, in bounds, and still editable.
    for rot in [90, 180, 270] {
        let rc = "BT /HR 12 Tf 1 0 0 1 30 280 Tm (Body line) Tj ET\n";
        let rsrc = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Rotate {rot} /Contents 4 0 R /Resources << /Font << /HR 5 0 R >> >> >>"),
            format!("<< /Length {} >>\nstream\n{rc}\nendstream", rc.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ]);
        let mut rd = open(&rsrc);
        let before = text::runs(&rd, 0).unwrap()[0].clone();
        rd.apply(Op::EditText {
            page: 0,
            index: 0,
            text: "Body line".into(),
            font: Some(FontSpec::Standard(StandardFont::TimesBold)),
            size: Some(14.0),
            color: Some([0.8, 0.1, 0.1]),
        })
        .unwrap();
        let rbytes = rd.to_bytes(&SaveOptions::default()).unwrap();
        let after = text::runs(&open(&rbytes), 0).unwrap()[0].clone();
        assert_eq!(after.blocked, None, "rot {rot}: styled run must stay editable");
        assert_eq!(after.font, "Times-Bold", "rot {rot}");
        assert!((after.size - 14.0).abs() < 0.1, "rot {rot}");
        let before_tall = (before.rect[3] - before.rect[1]) > (before.rect[2] - before.rect[0]);
        let after_tall = (after.rect[3] - after.rect[1]) > (after.rect[2] - after.rect[0]);
        assert_eq!(before_tall, after_tall, "rot {rot}: orientation changed {:?} -> {:?}", before.rect, after.rect);
        if rot == 180 {
            assert!(after.rect[2] <= before.rect[2] + 0.5, "rot 180: must grow left, not off-page: {:?} -> {:?}", before.rect, after.rect);
        }
    }

    // In-place editing preserves OCG/MCID marked content, content order, following line state,
    // an uninstalled subset font on colour/size-only edits, invisible OCR rendering mode, and
    // multiline text near the top edge.
    let ctx = concat!(
        "q 20 250 200 80 re W n /OC /L1 BDC /P << /MCID 0 >> BDC BT 0.2 0.5 0.1 rg /HR 12 Tf 1 0 0 1 30 300 Tm (Tagged) Tj 0 -30 Td (Follower) Tj ET EMC EMC Q\n",
        "BT /ZX 12 Tf 1 0 0 1 30 220 Tm (Custom) Tj ET\n",
        "BT 3 Tr /HR 12 Tf 1 0 0 1 30 160 Tm (OCR hidden) Tj ET\n",
        "BT 0 Tr /HR 12 Tf 1 0 0 1 30 392 Tm (Top) Tj ET\n",
    );
    let csrc = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources << /Font << /HR 5 0 R /ZX 6 0 R >> /Properties << /L1 7 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{ctx}\nendstream", ctx.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+Zyxwfont /Encoding /WinAnsiEncoding /FirstChar 65 /LastChar 122 /Widths [{}] >>", vec!["600"; 58].join(" ")),
        "<< /Type /OCG /Name (Layer 1) >>".into(),
    ]);
    let mut cd = open(&csrc);
    cd.apply(Op::EditText { page: 0, index: 0, text: "Tagged".into(), font: Some(FontSpec::Standard(StandardFont::TimesBold)), size: Some(16.0), color: Some([0.9, 0.1, 0.1]) }).unwrap();
    cd.apply(Op::EditText { page: 0, index: 2, text: "Custom".into(), font: None, size: Some(15.0), color: Some([0.1, 0.2, 0.8]) }).unwrap();
    cd.apply(Op::EditText { page: 0, index: 3, text: "OCR hidden".into(), font: None, size: Some(14.0), color: Some([0.9, 0.0, 0.0]) }).unwrap();
    cd.apply(Op::EditText { page: 0, index: 4, text: "Line one\nLine two".into(), font: Some(FontSpec::Standard(StandardFont::HelveticaBold)), size: Some(24.0), color: None }).unwrap();
    let cruns = text::runs(&cd, 0).unwrap();
    assert_eq!(cruns[0].text, "Tagged");
    assert_eq!(cruns[0].font, "Times-Bold");
    assert_eq!(cruns[1].text, "Follower");
    assert_eq!(cruns[1].font, "Helvetica");
    assert!((cruns[1].size - 12.0).abs() < 0.1);
    assert!((cruns[1].color[1] - 0.5).abs() < 0.02, "following line must keep green fill: {:?}", cruns[1].color);
    assert_eq!(cruns[2].font, "Zyxwfont", "size/colour-only edit must keep the run's own font");
    assert!((cruns[2].size - 15.0).abs() < 0.1);
    assert!(!cruns[3].visible, "invisible OCR run must stay invisible");
    assert_eq!(cruns[4].text, "Line one");
    assert_eq!(cruns[5].text, "Line two");
    let pid = cd.page(0).unwrap();
    let pd = cd.get_dict(pid).unwrap();
    let stream = match cd.resolve(pd.get(b"Contents").unwrap()) {
        reader_ops::pdf::Obj::Stream(st) => String::from_utf8_lossy(&cd.stream_decoded(&st).unwrap()).into_owned(),
        other => panic!("expected single content stream, got {other:?}"),
    };
    let (bdc, tagged, emc) = (stream.find("/MCID 0").unwrap(), stream.find("(Tagged)").unwrap(), stream.find("EMC").unwrap());
    assert!(bdc < tagged && tagged < emc, "styled run escaped marked content: {stream}");
}

/// Regression for producers such as Microsoft Print To PDF: Type0 CID fonts named `/CIDFont+F*`
/// with `/Flags 6` (misleading Serif bit) and no `/FontFamily` or `/FontWeight` must read their
/// real family, sans/serif/mono class, weight and slant from the embedded `FontFile2` stream.
#[test]
fn opaque_embedded_cid_font_samples_real_family_and_style() {
    use flate2::read::ZlibDecoder;
    use reader_ops::edit::{FontSpec, StandardFont, text as page_text};
    use std::io::Read;

    let inflate = |packed: &[u8]| -> Vec<u8> {
        let mut out = Vec::new();
        ZlibDecoder::new(packed).read_to_end(&mut out).unwrap();
        out
    };
    let make_pdf = |ttf: &[u8], base_font: &str, size_tf: f64| -> Vec<u8> {
        let content = format!(
            "0.75 0 0 -0.75 0 792 cm\nBT /F1 {size_tf:.4} Tf 1 0 0 -1 100 100 Tm <00240025> Tj ET\n"
        );
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n");
        let mut offs = vec![0usize];
        let mut add = |body: &[u8]| {
            offs.push(out.len());
            let n = offs.len() - 1;
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };
        add(b"<< /Type /Catalog /Pages 2 0 R >>");
        add(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>");
        add(b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 8 0 R >>");
        add(format!("<< /Type /Font /Subtype /Type0 /BaseFont /{base_font} /Encoding /Identity-H /DescendantFonts [5 0 R] >>").as_bytes());
        add(format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{base_font} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /CIDToGIDMap /Identity /DW 600 /FontDescriptor 6 0 R >>").as_bytes());
        // Flags 6 sets the PDF Serif + Symbolic bits (as Microsoft Print To PDF emits) with no
        // /FontFamily and no /FontWeight.
        add(format!("<< /Type /FontDescriptor /FontName /{base_font} /Flags 6 /Ascent 905 /Descent -211 /CapHeight 716 /ItalicAngle 0 /StemV 80 /FontBBox [-100 -211 1000 905] /FontFile2 7 0 R >>").as_bytes());
        let mut font_obj = format!("<< /Length {} >>\nstream\n", ttf.len()).into_bytes();
        font_obj.extend_from_slice(ttf);
        font_obj.extend_from_slice(b"\nendstream");
        add(&font_obj);
        add(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).as_bytes());
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
        for o in &offs[1..] {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offs.len()).as_bytes());
        out
    };

    // 1. Embedded Sans Bold under /CIDFont+F2 + /Flags 6 -> bold sans at 12.5 pt, never Times.
    let sans_bold = inflate(include_bytes!("../../fonts/LiberationSans-Bold.ttf.z"));
    let doc = open(&make_pdf(&sans_bold, "CIDFont+F2", 16.6085));
    let spans = page_text::page_styles(&doc, 0).unwrap();
    assert_eq!(spans.len(), 1);
    let st = &spans[0].style;
    assert!(st.bold && !st.italic, "expected bold non-italic, got {st:?}");
    assert!((st.size - 12.5).abs() < 0.05, "expected 12.5 pt, got {}", st.size);
    let is_sans_bold = |font: &Option<FontSpec>| match font {
        Some(FontSpec::Standard(StandardFont::HelveticaBold)) => true,
        Some(FontSpec::System(n)) => n.eq_ignore_ascii_case("Liberation Sans Bold"),
        _ => false,
    };
    let is_sans_bi = |font: &Option<FontSpec>| match font {
        Some(FontSpec::Standard(StandardFont::HelveticaBoldOblique)) => true,
        Some(FontSpec::System(n)) => n.eq_ignore_ascii_case("Liberation Sans Bold Italic"),
        _ => false,
    };
    let is_mono_reg = |font: &Option<FontSpec>| match font {
        Some(FontSpec::Standard(StandardFont::Courier)) => true,
        Some(FontSpec::System(n)) => n.eq_ignore_ascii_case("Liberation Mono"),
        _ => false,
    };
    assert!(is_sans_bold(&st.font), "expected sans bold, got {:?}", st.font);
    assert!(!matches!(st.font, Some(FontSpec::Standard(StandardFont::TimesRoman | StandardFont::TimesBold))));

    // 2. Embedded Sans Bold Italic under /CIDFont+F1 + /Flags 6 -> bold italic sans.
    let sans_bi = inflate(include_bytes!("../../fonts/LiberationSans-BoldItalic.ttf.z"));
    let doc = open(&make_pdf(&sans_bi, "CIDFont+F1", 12.0));
    let spans = page_text::page_styles(&doc, 0).unwrap();
    assert_eq!(spans.len(), 1);
    assert!(spans[0].style.bold && spans[0].style.italic, "got {:?}", spans[0].style);
    assert!(is_sans_bi(&spans[0].style.font), "got {:?}", spans[0].style.font);

    // 3. Embedded Monospace Regular under /CIDFont+F3 + /Flags 6 -> monospace, never Times.
    let mono = inflate(include_bytes!("../../fonts/LiberationMono-Regular.ttf.z"));
    let doc = open(&make_pdf(&mono, "CIDFont+F3", 12.0));
    let spans = page_text::page_styles(&doc, 0).unwrap();
    assert_eq!(spans.len(), 1);
    assert!(!spans[0].style.bold && !spans[0].style.italic);
    assert!(is_mono_reg(&spans[0].style.font), "got {:?}", spans[0].style.font);

    // 4. Reused Form XObject carrying an opaque /CIDFont+F2 + /Flags 6 also resolves via the
    // shared embedded-font cache without re-decoding on every invocation.
    let form_content = "0.75 0 0 -0.75 0 792 cm\nBT /F1 16.6085 Tf 1 0 0 -1 100 100 Tm <00240025> Tj ET\n";
    let page_content = "q /Fm Do Q\nq 1 0 0 1 0 -40 cm /Fm Do Q\n";
    let mut form_pdf = Vec::new();
    form_pdf.extend_from_slice(b"%PDF-1.7\n");
    let mut foffs = vec![0usize];
    let mut fadd = |body: &[u8]| {
        foffs.push(form_pdf.len());
        let n = foffs.len() - 1;
        form_pdf.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        form_pdf.extend_from_slice(body);
        form_pdf.extend_from_slice(b"\nendobj\n");
    };
    fadd(b"<< /Type /Catalog /Pages 2 0 R >>");
    fadd(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>");
    fadd(b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Fm 8 0 R >> >> /Contents 9 0 R >>");
    fadd(b"<< /Type /Font /Subtype /Type0 /BaseFont /CIDFont+F2 /Encoding /Identity-H /DescendantFonts [5 0 R] >>");
    fadd(b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /CIDFont+F2 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /CIDToGIDMap /Identity /DW 600 /FontDescriptor 6 0 R >>");
    fadd(b"<< /Type /FontDescriptor /FontName /CIDFont+F2 /Flags 6 /Ascent 905 /Descent -211 /CapHeight 716 /ItalicAngle 0 /StemV 80 /FontBBox [-100 -211 1000 905] /FontFile2 7 0 R >>");
    let mut font_obj = format!("<< /Length {} >>\nstream\n", sans_bold.len()).into_bytes();
    font_obj.extend_from_slice(&sans_bold);
    font_obj.extend_from_slice(b"\nendstream");
    fadd(&font_obj);
    fadd(format!("<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Length {} >>\nstream\n{form_content}\nendstream", form_content.len()).as_bytes());
    fadd(format!("<< /Length {} >>\nstream\n{page_content}\nendstream", page_content.len()).as_bytes());
    let fxref = form_pdf.len();
    form_pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", foffs.len()).as_bytes());
    for o in &foffs[1..] {
        form_pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    form_pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{fxref}\n%%EOF\n", foffs.len()).as_bytes());
    let fdoc = open(&form_pdf);
    let fspans = page_text::page_styles(&fdoc, 0).unwrap();
    assert_eq!(fspans.len(), 2);
    for sp in &fspans {
        assert!(sp.style.bold && !sp.style.italic, "got {:?}", sp.style);
        assert!(is_sans_bold(&sp.style.font), "got {:?}", sp.style.font);
    }

    // 5. When system Arial Bold is installed, an opaque /CIDFont+F2 carrying Arial Bold resolves
    // both style sampling ("Arial Bold") and page_font_families ("Arial").
    if std::env::var_os("READER_TEST_SYSTEM_FONTS").is_some()
        && let Some((data, 0)) = reader_core::fonts::family("Arial", true, false)
        && annots::text_box_font_available(&FontSpec::System("Arial Bold".into()))
    {
        let doc = open(&make_pdf((*data).as_ref(), "CIDFont+F2", 16.6085));
        let spans = page_text::page_styles(&doc, 0).unwrap();
        assert_eq!(spans[0].style.font, Some(FontSpec::System("Arial Bold".into())));
        assert!(spans[0].style.bold && !spans[0].style.italic);
        assert_eq!(annots::page_font_families(&doc, 0), [Some(FontSpec::System("Arial".into()))]);
    }
}

/// Embedded SFNT metadata overrides misleading PDF flags and substring-prone names, non-SFNT
/// CFF `FontFile3` streams do not consume the SFNT decode budget, and malformed fonts fall back.
#[test]
fn embedded_font_metadata_bounds_flags_and_non_sfnt_streams() {
    use flate2::read::ZlibDecoder;
    use reader_ops::edit::{FontSpec, StandardFont, text as page_text};
    use std::io::Read;

    let inflate = |packed: &[u8]| -> Vec<u8> {
        let mut out = Vec::new();
        ZlibDecoder::new(packed).read_to_end(&mut out).unwrap();
        out
    };
    let sans_regular = inflate(include_bytes!("../../fonts/LiberationSans-Regular.ttf.z"));
    let sans_bold = inflate(include_bytes!("../../fonts/LiberationSans-Bold.ttf.z"));

    struct Embedded<'a> {
        base: &'a str,
        flags: i64,
        file_key: &'a str,
        subtype: Option<&'a str>,
        data: &'a [u8],
    }
    fn add_obj(out: &mut Vec<u8>, offs: &mut Vec<usize>, body: &[u8]) {
        offs.push(out.len());
        let n = offs.len() - 1;
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let make_pdf = |fonts: &[Embedded], sizes: &[f64]| -> Vec<u8> {
        assert_eq!(fonts.len(), sizes.len());
        let mut content = String::new();
        for (i, size) in sizes.iter().enumerate() {
            let y = 740.0 - i as f64 * 10.0;
            content.push_str(&format!("BT /F{i} {size:.4} Tf 1 0 0 1 20 {y:.1} Tm (A) Tj ET\n"));
        }
        let mut font_refs = String::new();
        for i in 0..fonts.len() {
            font_refs.push_str(&format!("/F{i} {} 0 R ", 5 + i * 3));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = vec![0usize];
        add_obj(&mut out, &mut offs, b"<< /Type /Catalog /Pages 2 0 R >>");
        add_obj(&mut out, &mut offs, b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>");
        add_obj(&mut out, &mut offs, format!("<< /Type /Page /Parent 2 0 R /Resources << /Font << {font_refs}>> >> /Contents 4 0 R >>").as_bytes());
        add_obj(&mut out, &mut offs, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).as_bytes());
        for (i, f) in fonts.iter().enumerate() {
            let n = 5 + i * 3;
            let font = format!("<< /Type /Font /Subtype /Type1 /BaseFont /{} /Encoding /WinAnsiEncoding /FirstChar 65 /LastChar 65 /Widths [600] /FontDescriptor {} 0 R >>", f.base, n + 1);
            add_obj(&mut out, &mut offs, font.as_bytes());
            let descriptor = format!("<< /Type /FontDescriptor /FontName /{} /Flags {} /Ascent 905 /Descent -211 /CapHeight 716 /ItalicAngle 0 /StemV 80 /FontBBox [-100 -211 1000 905] /{} {} 0 R >>", f.base, f.flags, f.file_key, n + 2);
            add_obj(&mut out, &mut offs, descriptor.as_bytes());
            let header = match f.subtype {
                Some(sub) => format!("<< /Subtype /{sub} /Length {} >>\nstream\n", f.data.len()),
                None => format!("<< /Length {} >>\nstream\n", f.data.len()),
            };
            let mut body = header.into_bytes();
            body.extend_from_slice(f.data);
            body.extend_from_slice(b"\nendstream");
            add_obj(&mut out, &mut offs, &body);
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
        for o in &offs[1..] {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offs.len()).as_bytes());
        out
    };

    let is_regular_sans = |font: &Option<FontSpec>| match font {
        None | Some(FontSpec::Standard(StandardFont::Helvetica)) => true,
        Some(FontSpec::System(n)) => n.eq_ignore_ascii_case("Liberation Sans"),
        _ => false,
    };

    // 1. Misleading /Flags 65 (FixedPitch + Italic) and ForceBold, plus names with substring
    // false positives ("code", "demi", "ital"), still resolve from the embedded regular
    // proportional sans program.
    let misleading = [
        Embedded { base: "FakeUnicodeFace", flags: 65, file_key: "FontFile2", subtype: None, data: &sans_regular },
        Embedded { base: "AcademicFace-Regular", flags: 1 << 18, file_key: "FontFile2", subtype: None, data: &sans_regular },
        Embedded { base: "DigitalFace-Regular", flags: 65 | (1 << 18), file_key: "FontFile2", subtype: None, data: &sans_regular },
    ];
    let spans = page_text::page_styles(&open(&make_pdf(&misleading, &[10.0, 12.0, 14.0])), 0).unwrap();
    assert_eq!(spans.len(), 3);
    for sp in &spans {
        assert!(!sp.style.bold && !sp.style.italic, "misleading flags leaked: {:?}", sp.style);
        assert!(is_regular_sans(&sp.style.font), "expected proportional regular sans, got {:?}", sp.style.font);
    }

    // 2. 64 non-SFNT /FontFile3 streams (/Subtype /CIDFontType0C) must not consume MAX_DECODES:
    // the 65th FontFile2 font still resolves as bold sans.
    let mut many: Vec<Embedded> = (0..64)
        .map(|_| Embedded { base: "CIDFont+CFF", flags: 0, file_key: "FontFile3", subtype: Some("CIDFontType0C"), data: b"not-an-sfnt-cff" })
        .collect();
    many.push(Embedded { base: "CIDFont+F2", flags: 6, file_key: "FontFile2", subtype: None, data: &sans_bold });
    let mut sizes = vec![8.0; 64];
    sizes.push(14.0);
    let spans = page_text::page_styles(&open(&make_pdf(&many, &sizes)), 0).unwrap();
    assert_eq!(spans.len(), 65);
    let last = spans.iter().find(|s| (s.style.size - 14.0).abs() < 0.05).expect("65th span");
    assert!(last.style.bold && !last.style.italic, "got {:?}", last.style);
    assert!(
        matches!(&last.style.font, Some(FontSpec::Standard(StandardFont::HelveticaBold)))
            || matches!(&last.style.font, Some(FontSpec::System(n)) if n.eq_ignore_ascii_case("Liberation Sans Bold")),
        "got {:?}",
        last.style.font
    );

    // 3. Malformed/truncated SFNT bytes fall back cleanly without panicking.
    let truncated = [Embedded { base: "CIDFont+Bad", flags: 0, file_key: "FontFile2", subtype: None, data: &sans_bold[..64] }];
    let spans = page_text::page_styles(&open(&make_pdf(&truncated, &[12.0])), 0).unwrap();
    assert_eq!(spans.len(), 1);
    assert!(!spans[0].style.bold && !spans[0].style.italic);
    assert!(is_regular_sans(&spans[0].style.font), "got {:?}", spans[0].style.font);
}

fn dest_inspector(catalog_extra: &str, links: &[&str], extra: &[String]) -> Inspector {
    let annot_start = 4 + extra.len();
    let annot_refs: Vec<String> = (0..links.len()).map(|i| format!("{} 0 R", annot_start + i)).collect();
    let page = if annot_refs.is_empty() {
        "<< /Type /Page /Parent 2 0 R >>".to_string()
    } else {
        format!("<< /Type /Page /Parent 2 0 R /Annots [{}] >>", annot_refs.join(" "))
    };
    let mut objs = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>"),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        page,
    ];
    objs.extend(extra.iter().cloned());
    for key in links {
        objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [10 10 50 50] /Dest ({key}) >>"));
    }
    Inspector::open(Arc::new(Bytes::Owned(pdf(&objs))), None).unwrap()
}

fn resolved(ins: &Inspector) -> Vec<Option<Dest>> {
    ins.links(0).unwrap().into_iter().map(|l| l.action.dest).collect()
}

fn named(ins: &Inspector, key: &str) -> Option<reader_ops::inspect::NamedDestInfo> {
    ins.destinations().into_iter().find(|d| d.name == key)
}

fn dest_value(dest: &Option<Dest>) -> serde_json::Value {
    serde_json::to_value(dest).unwrap()
}

fn check_fallback(catalog: &str, keys: &[&str], extra: &[String]) -> Inspector {
    let ins = dest_inspector(catalog, keys, extra);
    let links = resolved(&ins);
    assert_eq!(links.len(), keys.len());
    for (key, dest) in keys.iter().zip(&links) {
        match (named(&ins, key), dest) {
            (Some(info), Some(dest)) => {
                assert_eq!(dest.page, info.page, "{key}");
                assert_eq!(Some(dest.fit.as_str()), info.fit.as_deref(), "{key}");
                assert_eq!(dest.y.map(|y| (y as f64 * 100.0).round() / 100.0), info.top, "{key}");
            }
            (None, None) => {}
            _ => panic!("fallback/link mismatch for {key}"),
        }
    }
    ins
}

#[test]
fn named_dest_ordered_tree_and_missing_names_are_clean() {
    let extra = vec![
        "<< /Kids [5 0 R 6 0 R] >>".into(),
        "<< /Limits [(a) (b)] /Names [(a) [3 0 R /FitH 100] (b) [3 0 R /XYZ 10 20 2]] >>".into(),
        "<< /Limits [(c) (d)] /Names [(c) [3 0 R /FitR 0 0 100 200] (d) [3 0 R /Fit]] >>".into(),
    ];
    let keys = ["a", "b", "c", "d", "missing"];
    let ins = dest_inspector("/Names << /Dests 4 0 R >>", &keys, &extra);
    let links = resolved(&ins);
    assert_eq!(links[0].as_ref().unwrap().fit, "FitH");
    assert_eq!(links[1].as_ref().unwrap().fit, "XYZ");
    assert_eq!(links[2].as_ref().unwrap().fit, "FitR");
    assert_eq!(links[3].as_ref().unwrap().fit, "Fit");
    assert!(links[4].is_none());
    for (key, dest) in keys.iter().zip(&links) {
        match (named(&ins, key), dest) {
            (Some(info), Some(dest)) => {
                assert_eq!(dest.page, info.page, "{key}");
                assert_eq!(Some(dest.fit.as_str()), info.fit.as_deref(), "{key}");
            }
            (None, None) => {}
            _ => panic!("ordered lookup mismatch for {key}"),
        }
    }
    for _ in 0..32 {
        let spare = dest_inspector("/Names << /Dests 4 0 R >>", &["missing"], &extra);
        assert!(resolved(&spare).remove(0).is_none());
        assert_eq!(spare.destinations().len(), 4);
        assert!(named(&spare, "missing").is_none());
    }
    for (catalog, count) in [
        ("", 0),
        ("/Names << /Other << /Names [(key) [3 0 R /Fit]] >> >>", 0),
        ("/Names << /Dests << /Names [(other) [3 0 R /Fit]] >> >>", 1),
    ] {
        let missing = dest_inspector(catalog, &["key"], &[]);
        assert!(resolved(&missing).remove(0).is_none(), "{catalog}");
        assert_eq!(missing.destinations().len(), count, "{catalog}");
        assert!(named(&missing, "key").is_none(), "{catalog}");
    }
}

#[test]
fn named_dest_malformed_trees_match_destinations() {
    // Unordered leaf /Names.
    let ins = check_fallback("/Names << /Dests 4 0 R >>", &["a", "b"], &["<< /Names [(b) [3 0 R /Fit] (a) [3 0 R /FitH 50]] >>".into()]);
    let links = resolved(&ins);
    assert_eq!(links[0].as_ref().unwrap().fit, "FitH");
    assert_eq!(links[1].as_ref().unwrap().fit, "Fit");

    // Overlapping /Kids /Limits, with a duplicate key where the later leaf wins.
    let extra = vec![
        "<< /Kids [5 0 R 6 0 R] >>".into(),
        "<< /Limits [(a) (m)] /Names [(a) [3 0 R /Fit] (m) [3 0 R /FitH 10]] >>".into(),
        "<< /Limits [(m) (z)] /Names [(m) [3 0 R /FitR 1 2 3 4] (z) [3 0 R /FitV 200]] >>".into(),
    ];
    let ins = check_fallback("/Names << /Dests 4 0 R >>", &["m", "z"], &extra);
    let links = resolved(&ins);
    assert_eq!(links[0].as_ref().unwrap().fit, "FitR");
    assert_eq!(links[1].as_ref().unwrap().fit, "FitV");

    // Three-element /Limits array with a dangling third reference, and reversed /Limits bounds.
    check_fallback("/Names << /Dests 4 0 R >>", &["a"], &["<< /Limits [(a) (z) 99 0 R] /Names [(a) [3 0 R /Fit]] >>".into()]);
    check_fallback("/Names << /Dests 4 0 R >>", &["a"], &["<< /Limits [(z) (a)] /Names [(a) [3 0 R /Fit]] >>".into()]);

    // Parent-mismatched /Limits, child low below parent low and child high above parent high.
    let low = vec![
        "<< /Limits [(b) (y)] /Kids [5 0 R] >>".into(),
        "<< /Limits [(a) (x)] /Names [(a) [3 0 R /Fit]] >>".into(),
    ];
    assert_eq!(check_fallback("/Names << /Dests 4 0 R >>", &["a"], &low).links(0).unwrap()[0].action.dest.as_ref().unwrap().fit, "Fit");
    let high = vec![
        "<< /Limits [(a) (x)] /Kids [5 0 R] >>".into(),
        "<< /Limits [(b) (z)] /Names [(z) [3 0 R /FitV 90]] >>".into(),
    ];
    assert_eq!(check_fallback("/Names << /Dests 4 0 R >>", &["z"], &high).links(0).unwrap()[0].action.dest.as_ref().unwrap().fit, "FitV");

    // Duplicate key where the later duplicate is invalid or cyclic: the earlier valid one wins.
    let invalid = check_fallback("/Names << /Dests 4 0 R >>", &["k"], &["<< /Names [(k) [3 0 R /Fit] (k) 42] >>".into()]);
    assert_eq!(invalid.links(0).unwrap()[0].action.dest.as_ref().unwrap().fit, "Fit");
    let cyclic = check_fallback("/Names << /Dests 4 0 R >>", &["k"], &["<< /Names [(k) [3 0 R /FitH 50] (k) (k)] >>".into()]);
    assert_eq!(cyclic.links(0).unwrap()[0].action.dest.as_ref().unwrap().fit, "FitH");

    // Node with both /Names and /Kids still walks both in the fallback map.
    let both_extra = vec![
        "<< /Names [(a) [3 0 R /Fit] (b) [3 0 R /FitH 10]] /Kids [5 0 R] >>".into(),
        "<< /Limits [(c) (d)] /Names [(c) [3 0 R /FitR 0 0 10 10] (d) [3 0 R /FitV 5]] >>".into(),
    ];
    check_fallback("/Names << /Dests 4 0 R >>", &["a", "b", "c", "d"], &both_extra);

    // Cyclic /Kids terminates and matches the empty full walk.
    let cycle_extra = vec!["<< /Limits [(a) (z)] /Kids [5 0 R] >>".into(), "<< /Limits [(a) (z)] /Kids [4 0 R] >>".into()];
    let cyc = check_fallback("/Names << /Dests 4 0 R >>", &["a"], &cycle_extra);
    assert!(resolved(&cyc).remove(0).is_none());
    assert!(cyc.destinations().is_empty());
}

#[test]
fn named_dest_alias_chains_and_cycles_are_order_independent() {
    let mut entries: Vec<(String, String)> = (0..18).map(|i| (format!("n{i}"), format!("/n{}", i + 1))).collect();
    entries.push(("n18".into(), "[3 0 R /Fit]".into()));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let list = entries.iter().map(|(k, v)| format!("({k}) {v}")).collect::<Vec<_>>().join(" ");
    let extra = vec![format!("<< /Names [{list}] >>")];
    let forward_keys = ["n0", "n2", "n5", "n18"];
    let forward = dest_inspector("/Names << /Dests 4 0 R >>", &forward_keys, &extra);
    let forward_links = resolved(&forward);
    let forward_vals: Vec<_> = forward_links.iter().map(dest_value).collect();
    assert_eq!(forward_vals[0], serde_json::Value::Null);
    for (idx, key) in forward_keys.iter().enumerate().skip(1) {
        let dest = forward_links[idx].as_ref().unwrap();
        assert_eq!(dest.fit, "Fit", "{key}");
        let info = named(&forward, key).unwrap();
        assert_eq!(dest.page, info.page);
        assert_eq!(Some(dest.fit.as_str()), info.fit.as_deref());
    }
    assert!(named(&forward, "n0").is_none());
    assert!(named(&forward, "n1").is_none());

    let reverse_keys = ["n18", "n5", "n2", "n0"];
    let reverse = dest_inspector("/Names << /Dests 4 0 R >>", &reverse_keys, &extra);
    let reverse_vals: Vec<_> = resolved(&reverse).iter().map(dest_value).collect();
    let reverse_back: Vec<_> = reverse_vals.into_iter().rev().collect();
    assert_eq!(forward_vals, reverse_back);
    assert_eq!(named(&forward, "n2").unwrap().page, named(&reverse, "n2").unwrap().page);

    let cycle_extra = vec!["<< /Names [(a) /b (b) /a (c) /c (d) [3 0 R /Fit]] >>".into()];
    let keys_a = ["a", "b", "c", "d"];
    let keys_b = ["b", "a", "c", "d"];
    let a = dest_inspector("/Names << /Dests 4 0 R >>", &keys_a, &cycle_extra);
    let b = dest_inspector("/Names << /Dests 4 0 R >>", &keys_b, &cycle_extra);
    let a_links = resolved(&a);
    let b_links = resolved(&b);
    assert!(a_links[0].is_none() && a_links[1].is_none() && a_links[2].is_none());
    assert!(b_links[0].is_none() && b_links[1].is_none() && b_links[2].is_none());
    assert_eq!(a_links[3].as_ref().unwrap().fit, "Fit");
    assert_eq!(b_links[3].as_ref().unwrap().fit, "Fit");
    assert_eq!(a.destinations().len(), 1);
}

#[test]
fn named_dest_legacy_tree_precedence_matches_full_map() {
    let both = dest_inspector(
        "/Dests << /k [3 0 R /Fit] >> /Names << /Dests << /Names [(k) [3 0 R /FitH 50]] >> >>",
        &["k"],
        &[],
    );
    assert_eq!(resolved(&both).remove(0).unwrap().fit, "FitH");
    assert_eq!(named(&both, "k").unwrap().fit.as_deref(), Some("FitH"));

    let invalid_tree = dest_inspector(
        "/Dests << /k [3 0 R /FitV 200] >> /Names << /Dests << /Names [(k) 42] >> >>",
        &["k"],
        &[],
    );
    assert_eq!(resolved(&invalid_tree).remove(0).unwrap().fit, "FitV");
    assert_eq!(named(&invalid_tree, "k").unwrap().fit.as_deref(), Some("FitV"));

    let legacy_only = dest_inspector("/Dests << /legacy [3 0 R /XYZ 10 20 1.5] >>", &["legacy", "other"], &[]);
    let links = resolved(&legacy_only);
    let legacy = links[0].as_ref().unwrap();
    assert_eq!((legacy.page, legacy.fit.as_str()), (Some(1), "XYZ"));
    assert_eq!(legacy.zoom, Some(1.5));
    assert!(links[1].is_none());
    let info = named(&legacy_only, "legacy").unwrap();
    assert_eq!(legacy.page, info.page);
    assert_eq!(Some(legacy.fit.as_str()), info.fit.as_deref());

    let mixed = dest_inspector(
        "/Dests << /legacy [3 0 R /Fit] >> /Names << /Dests << /Names [(tree) [3 0 R /FitH 10]] >> >>",
        &["tree", "legacy", "missing"],
        &[],
    );
    let links = resolved(&mixed);
    assert_eq!(links[0].as_ref().unwrap().fit, "FitH");
    assert_eq!(links[1].as_ref().unwrap().fit, "Fit");
    assert!(links[2].is_none());
}

#[test]
fn named_dest_huge_arrays_are_bounded_and_resolve_identically() {
    fn append_tail(parts: &mut Vec<String>) {
        for i in 6..520 {
            parts.push(match i % 3 {
                0 => format!("<< /Nested << /D [{i}] >> >>"),
                1 => format!("[[{i} [{i} 1]]]"),
                _ => i.to_string(),
            });
        }
    }
    let mut fitr_parts = vec!["3 0 R".to_string(), "/FitR".into(), "10".into(), "20".into(), "[1 [2 3]]".into(), "200".into()];
    append_tail(&mut fitr_parts);
    let fitr = format!("[{}]", fitr_parts.join(" "));
    let mut xyz_parts = vec!["3 0 R".to_string(), "/XYZ".into(), "15".into(), "25".into(), "1.5".into(), "[[9 [10]]]".into()];
    append_tail(&mut xyz_parts);
    let xyz = format!("[{}]", xyz_parts.join(" "));

    let ordered_extra = vec![format!("<< /Names [(huge_fitr) {fitr} (huge_xyz) {xyz}] >>")];
    let unordered_extra = vec![format!("<< /Names [(huge_xyz) {xyz} (huge_fitr) {fitr}] >>")];
    let keys = ["huge_fitr", "huge_xyz"];
    let ordered = dest_inspector("/Names << /Dests 4 0 R >>", &keys, &ordered_extra);
    let unordered = dest_inspector("/Names << /Dests 4 0 R >>", &keys, &unordered_extra);
    let ordered_links = resolved(&ordered);
    let unordered_links = resolved(&unordered);
    assert_eq!(ordered_links.iter().map(dest_value).collect::<Vec<_>>(), unordered_links.iter().map(dest_value).collect::<Vec<_>>());
    let fitr_dest = ordered_links[0].as_ref().unwrap();
    assert_eq!((fitr_dest.page, fitr_dest.fit.as_str()), (Some(1), "FitR"));
    let xyz_dest = ordered_links[1].as_ref().unwrap();
    assert_eq!((xyz_dest.page, xyz_dest.fit.as_str()), (Some(1), "XYZ"));
    assert_eq!(xyz_dest.zoom, Some(1.5));
    for (key, dest) in keys.iter().zip(&ordered_links) {
        let info = named(&ordered, key).unwrap();
        let dest = dest.as_ref().unwrap();
        assert_eq!(dest.page, info.page, "{key}");
        assert_eq!(Some(dest.fit.as_str()), info.fit.as_deref(), "{key}");
    }
}

fn decode_sig_rgba(sig: &edit::sign::Signature) -> (u32, u32, Vec<u8>) {
    let edit::sign::Ink::Image { png } = &sig.ink else {
        panic!("expected Ink::Image");
    };
    let mut dec = png::Decoder::new(std::io::Cursor::new(png));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let info = r.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[test]
fn transparent_png_signature_preserves_alpha_and_bright_yellow_color() {
    // Issue #1075: transparent RGBA PNG with saturated bright yellow rgb(255, 216, 0).
    let (w, h) = (80u32, 60u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 15..45 {
        for x in 20..60 {
            let i = ((y * w + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[255, 216, 0, 255]);
        }
    }
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&rgba).unwrap();
    }
    let sig = edit::sign::image("stamp.png", &bytes).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig);
    // Cropped to 40x30 yellow block plus 4px margin on each side -> 48x38.
    assert_eq!((cw, ch), (48, 38));
    // Corner margin stays transparent.
    assert_eq!(&out[0..4], &[0, 0, 0, 0]);
    // Interior yellow pixel keeps exact RGB and full alpha.
    let center = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[center..center + 4], &[255, 216, 0, 255]);

    // Placing and rendering the signature on white produces vivid yellow.
    let mut d = open(&edit::blank_pdf(300.0, 200.0));
    let (id, date) = annots::stamp();
    d.apply(Op::AddSignature { page: 0, rect: [50.0, 50.0, 200.0, 150.0], sig, id, date }).unwrap();
    let saved = Document::from_bytes(d.to_bytes(&SaveOptions::default()).unwrap(), None).unwrap();
    let bm = saved.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let px_i = ((100 * bm.width + 125) * 4) as usize;
    let px = [bm.data[px_i], bm.data[px_i + 1], bm.data[px_i + 2]];
    assert!(px[0] >= 245 && (208..=224).contains(&px[1]) && px[2] <= 12, "rendered yellow pixel was {px:?}");

    // Oversized transparent RGBA PNG (> 1200x600) downscales in premultiplied alpha space
    // without dark fringes on yellow edges.
    let (bw, bh) = (1600u32, 800u32);
    let mut big = vec![0u8; (bw * bh * 4) as usize];
    for y in 100..700 {
        for x in 100..1500 {
            let i = ((y * bw + x) * 4) as usize;
            big[i..i + 4].copy_from_slice(&[255, 216, 0, 255]);
        }
    }
    let mut big_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut big_bytes, bw, bh);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&big).unwrap();
    }
    let big_sig = edit::sign::image("big-stamp.png", &big_bytes).unwrap();
    let (dw, dh, dout) = decode_sig_rgba(&big_sig);
    assert!(dw <= 1200 && dh <= 600, "downscaled bounds exceeded: {dw}x{dh}");
    assert_eq!(dout[3], 0, "transparent corner lost after downscale");
    let mid = (((dh / 2) * dw + (dw / 2)) * 4) as usize;
    assert_eq!(&dout[mid..mid + 4], &[255, 216, 0, 255]);
    // Semi-transparent edge pixels must keep yellow hue (no dark RGB bleed from transparent black).
    for px in dout.as_chunks::<4>().0 {
        if px[3] > 0 {
            assert!(px[0] >= 250 && (212..=220).contains(&px[1]) && px[2] <= 4, "edge fringe detected: {px:?}");
        }
    }
}

#[test]
fn indexed_trns_and_grayscale_alpha_png_preserve_transparency() {
    // 1. Indexed PNG with tRNS chunk (index 0 = transparent, index 1 = bright yellow).
    let (w, h) = (40u32, 30u32);
    let mut idx = vec![0u8; (w * h) as usize];
    for y in 8..22 {
        for x in 10..30 {
            idx[(y * w + x) as usize] = 1;
        }
    }
    let mut indexed_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut indexed_png, w, h);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_palette(vec![0, 0, 0, 255, 216, 0]);
        enc.set_trns(vec![0, 255]);
        enc.write_header().unwrap().write_image_data(&idx).unwrap();
    }
    let sig = edit::sign::image("indexed.png", &indexed_png).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig);
    assert_eq!((cw, ch), (28, 22));
    assert_eq!(out[3], 0);
    let c = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[c..c + 4], &[255, 216, 0, 255]);

    // 2. Grayscale+Alpha PNG with light grey mark on transparent background.
    let mut ga = vec![0u8; (w * h * 2) as usize];
    for y in 8..22 {
        for x in 10..30 {
            let i = ((y * w + x) * 2) as usize;
            ga[i] = 220;
            ga[i + 1] = 255;
        }
    }
    let mut ga_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut ga_png, w, h);
        enc.set_color(png::ColorType::GrayscaleAlpha);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&ga).unwrap();
    }
    let sig_ga = edit::sign::image("ga.png", &ga_png).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig_ga);
    assert_eq!((cw, ch), (28, 22));
    assert_eq!(out[3], 0);
    let c = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[c..c + 4], &[220, 220, 220, 255]);

    // 3. RGB PNG with tRNS color-key transparency.
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 8..22 {
        for x in 10..30 {
            let i = ((y * w + x) * 3) as usize;
            rgb[i..i + 3].copy_from_slice(&[255, 216, 0]);
        }
    }
    let mut rgb_trns_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut rgb_trns_png, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_trns(vec![0, 0, 0, 0, 0, 0]); // transparent RGB key (0, 0, 0) as 16-bit BE values
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
    let sig_trns = edit::sign::image("rgb-trns.png", &rgb_trns_png).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig_trns);
    assert_eq!((cw, ch), (28, 22));
    assert_eq!(out[3], 0);
    let c = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[c..c + 4], &[255, 216, 0, 255]);
}

#[test]
fn opaque_colored_stamp_on_white_paper_keeps_vivid_yellow_and_removes_paper() {
    // All-opaque RGBA PNG (alpha == 255 everywhere): must STILL remove white paper, while keeping
    // bright yellow, red and blue ink fully opaque and vivid.
    let (w, h) = (180u32, 80u32);
    let mut rgba = vec![255u8; (w * h * 4) as usize];
    let fill = |buf: &mut [u8], x0: u32, x1: u32, y0: u32, y1: u32, rgb: [u8; 3]| {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                buf[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    };
    fill(&mut rgba, 20, 60, 20, 60, [255, 216, 0]);   // bright yellow
    fill(&mut rgba, 70, 110, 20, 60, [220, 20, 20]);  // red
    fill(&mut rgba, 120, 160, 20, 60, [0, 105, 219]); // blue
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&rgba).unwrap();
    }
    let sig = edit::sign::image("scanned-stamp.png", &bytes).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig);
    // Cropped around [20..160, 20..60] + 4px margin -> 148x48.
    assert_eq!((cw, ch), (148, 48));
    // White paper corners and gaps between blocks became transparent.
    assert_eq!(out[3], 0, "white paper corner must be transparent");
    let gap = (((ch / 2) * cw + 49) * 4) as usize;
    assert_eq!(out[gap + 3], 0, "white paper gap between stamps must be transparent");
    // Yellow block center stays fully opaque and vivid yellow (not washed-out translucent peach!).
    let y_px = (((ch / 2) * cw + 24) * 4) as usize;
    let y_col = [out[y_px], out[y_px + 1], out[y_px + 2], out[y_px + 3]];
    assert!(y_col[3] >= 250 && y_col[0] >= 250 && (212..=220).contains(&y_col[1]) && y_col[2] <= 5, "yellow eroded to {y_col:?}");
    // Red block center stays opaque red.
    let r_px = (((ch / 2) * cw + 74) * 4) as usize;
    let r_col = [out[r_px], out[r_px + 1], out[r_px + 2], out[r_px + 3]];
    assert!(r_col[3] >= 230 && r_col[0] >= 210 && r_col[1] <= 30 && r_col[2] <= 30, "red eroded to {r_col:?}");
    // Blue block center stays opaque blue.
    let b_px = (((ch / 2) * cw + 124) * 4) as usize;
    let b_col = [out[b_px], out[b_px + 1], out[b_px + 2], out[b_px + 3]];
    assert!(b_col[3] >= 250 && b_col[0] <= 10 && (95..=115).contains(&b_col[1]) && b_col[2] >= 210, "blue eroded to {b_col:?}");
}

#[test]
fn placed_signature_sets_subj_without_contents_or_note_markers() {
    // Issue #1076: visual signature /Stamp uses /Subj ("Signature") and omits /Contents so neither
    // the app nor other PDF viewers show a comment bubble on a signature without a user note.
    let mut d = open(&edit::blank_pdf(300.0, 400.0));
    let sig = edit::sign::drawn(&[vec![[0.0, 10.0], [80.0, 10.0]]], 3.0, [0.0, 0.0, 0.0]).unwrap();
    let (id, date) = annots::stamp();
    let annot_ref = match d.apply(Op::AddSignature { page: 0, rect: [40.0, 100.0, 180.0, 140.0], sig, id, date }).unwrap() {
        edit::OpResult::Annot(r) => r,
        other => panic!("expected Annot ref, got {other:?}"),
    };
    let dict = d.get_dict(annot_ref).unwrap();
    assert!(dict.get(b"Contents").is_none(), "signature /Stamp must not set /Contents");
    assert_eq!(edit::stamps::words_of(&d, annot_ref), "Signature");
    let rows = edit::markup_summary::extract_all_markups(&d).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, "Signature");
    assert_eq!(rows[0].contents, "");

    let bytes = d.to_bytes(&SaveOptions::default()).unwrap();
    let inspector = Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None).unwrap();
    let inspected = inspector.annotations(0).unwrap();
    assert_eq!(inspected.len(), 1);
    assert_eq!(inspected[0].subtype, "Stamp");
    assert_eq!(inspected[0].subject.as_deref(), Some("Signature"));
    assert_eq!(inspected[0].contents, None);

    let doc = Document::from_bytes(bytes, None).unwrap();
    let page_annots = doc.annots(0);
    assert_eq!(page_annots.len(), 1);
    assert_eq!(page_annots[0].contents, None);
    assert!(!page_annots[0].listed(), "plain visual signature must not be listed as a note");
    assert!(reader_core::notes::markers(&doc, 0, 1.0, 100.0, Default::default()).is_empty());
}

#[test]
fn sixteen_bit_interlaced_and_blank_transparent_pngs() {
    // 1. 16-bit RGBA PNG with bright yellow on transparent background.
    let (w, h) = (40u32, 30u32);
    let mut rgba16 = vec![0u8; (w * h * 8) as usize];
    for y in 8..22 {
        for x in 10..30 {
            let i = ((y * w + x) * 8) as usize;
            rgba16[i..i + 8].copy_from_slice(&[255, 255, 216, 216, 0, 0, 255, 255]);
        }
    }
    let mut png16 = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png16, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Sixteen);
        enc.write_header().unwrap().write_image_data(&rgba16).unwrap();
    }
    let sig16 = edit::sign::image("yellow16.png", &png16).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig16);
    assert_eq!((cw, ch), (28, 22));
    assert_eq!(out[3], 0);
    let c = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[c..c + 4], &[255, 216, 0, 255]);

    // 2. Real Adam7 interlaced transparent RGBA PNG (16x16 with 8x8 yellow center).
    let (iw, ih) = (16usize, 16usize);
    let mut grid = vec![[0u8; 4]; iw * ih];
    for y in 4..12 {
        for x in 4..12 {
            grid[y * iw + x] = [255, 216, 0, 255];
        }
    }
    let adam7: [(usize, usize, usize, usize); 7] = [
        (0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2),
    ];
    let mut raw = Vec::new();
    for (x0, y0, dx, dy) in adam7 {
        let mut y = y0;
        while y < ih {
            raw.push(0); // filter None
            let mut x = x0;
            while x < iw {
                raw.extend_from_slice(&grid[y * iw + x]);
                x += dx;
            }
            y += dy;
        }
    }
    let mut idat = Vec::new();
    {
        use std::io::Write as _;
        let mut z = flate2::write::ZlibEncoder::new(&mut idat, flate2::Compression::default());
        z.write_all(&raw).unwrap();
        z.finish().unwrap();
    }
    let mut interlaced = b"\x89PNG\r\n\x1a\n".to_vec();
    let push_chunk = |dst: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
        dst.extend_from_slice(kind);
        dst.extend_from_slice(data);
        let mut crc = 0xFFFF_FFFFu32;
        for &b in kind.iter().chain(data.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        dst.extend_from_slice(&(!crc).to_be_bytes());
    };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(iw as u32).to_be_bytes());
    ihdr.extend_from_slice(&(ih as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 1]); // 8-bit RGBA, Adam7 interlace = 1
    push_chunk(&mut interlaced, b"IHDR", &ihdr);
    push_chunk(&mut interlaced, b"IDAT", &idat);
    push_chunk(&mut interlaced, b"IEND", &[]);
    let sig_i = edit::sign::image("yellow-adam7.png", &interlaced).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig_i);
    assert_eq!((cw, ch), (16, 16));
    assert_eq!(out[3], 0);
    let mid = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    assert_eq!(&out[mid..mid + 4], &[255, 216, 0, 255]);

    // 3. All-transparent PNG is rejected cleanly as blank.
    let mut empty_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut empty_png, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&vec![0u8; (w * h * 4) as usize]).unwrap();
    }
    assert!(edit::sign::image("empty.png", &empty_png).is_err());

    // 4. Oversized sparse ultra-faint PNG (isolated alpha=1 pixels that round to 0 on downscale)
    //    is rejected cleanly as blank rather than emitting an all-transparent signature.
    let (fw, fh) = (2400u32, 1200u32);
    let mut faint = vec![0u8; (fw * fh * 4) as usize];
    faint[0..4].copy_from_slice(&[255, 216, 0, 1]);
    let last = ((fw * fh - 1) * 4) as usize;
    faint[last..last + 4].copy_from_slice(&[255, 216, 0, 1]);
    let mut faint_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut faint_png, fw, fh);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&faint).unwrap();
    }
    assert!(edit::sign::image("faint.png", &faint_png).is_err());
}

#[test]
fn paper_removal_handles_shadowed_gradient_tinted_glare_and_large_solid_yellow() {
    let encode = |w: u32, h: u32, rgba: &[u8]| {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(rgba).unwrap();
        out
    };

    // 1. Shadowed white paper: left half 240, right half 110, dark stroke in center-left.
    let (w, h) = (256u32, 128u32);
    let mut rgba = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = if x < 128 { 240 } else { 110 };
            let i = ((y * w + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    for y in 60..68 {
        for x in 40..90 {
            let i = ((y * w + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[10, 10, 10, 255]);
        }
    }
    let sig = edit::sign::image("shadow.png", &encode(w, h, &rgba)).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig);
    // The shadowed right half (x >= 144) must be completely removed, unlike a global-threshold fallback
    // that would turn the entire shadowed half opaque (leaving cw > 210).
    assert!(cw <= 120, "shadowed paper half stayed opaque in crop: {cw}x{ch}");
    assert_eq!(out[3], 0);

    // 2. Smooth illumination gradient (245 -> 100 across x) with thin black stroke.
    let (gw, gh) = (512u32, 128u32);
    let mut grad = vec![255u8; (gw * gh * 4) as usize];
    for y in 0..gh {
        for x in 0..gw {
            let v = (245.0 - 145.0 * (x as f32 / (gw - 1) as f32)).round() as u8;
            let i = ((y * gw + x) * 4) as usize;
            grad[i..i + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    for y in 62..66 {
        for x in 100..200 {
            let i = ((y * gw + x) * 4) as usize;
            grad[i..i + 4].copy_from_slice(&[10, 10, 10, 255]);
        }
    }
    let sig_grad = edit::sign::image("grad.png", &encode(gw, gh, &grad)).unwrap();
    let (cw, ch, _) = decode_sig_rgba(&sig_grad);
    assert!(cw <= 120 && ch <= 24, "gradient background leaked into crop: {cw}x{ch}");

    // 3a. Warm tinted paper (240, 220, 190) with a pure white specular glare highlight (255, 255, 255):
    //     glare is brighter in every channel than paper, so it must stay completely transparent.
    let mut warm = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let col = if (160..184).contains(&x) && (20..44).contains(&y) {
                [255, 255, 255, 255]
            } else {
                [240, 220, 190, 255]
            };
            let i = ((y * w + x) * 4) as usize;
            warm[i..i + 4].copy_from_slice(&col);
        }
    }
    for y in 80..88 {
        for x in 40..90 {
            let i = ((y * w + x) * 4) as usize;
            warm[i..i + 4].copy_from_slice(&[10, 10, 10, 255]);
        }
    }
    let sig_warm = edit::sign::image("warm-glare.png", &encode(w, h, &warm)).unwrap();
    let (cw, ch, _) = decode_sig_rgba(&sig_warm);
    assert!(cw <= 70 && ch <= 24, "white glare on warm paper leaked into crop: {cw}x{ch}");

    // 3b. Yellow-tinted paper (255, 240, 120) with a large 25%-area bright glare quadrant (255, 255, 250):
    //     the sheet's tinted paper blocks must stay transparent (not snapped to the glare quadrant).
    let mut tinted = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let col = if x >= 128 && y < 64 { [255, 255, 250, 255] } else { [255, 240, 120, 255] };
            let i = ((y * w + x) * 4) as usize;
            tinted[i..i + 4].copy_from_slice(&col);
        }
    }
    for y in 80..88 {
        for x in 40..90 {
            let i = ((y * w + x) * 4) as usize;
            tinted[i..i + 4].copy_from_slice(&[10, 10, 10, 255]);
        }
    }
    let sig_tinted = edit::sign::image("tinted-glare.png", &encode(w, h, &tinted)).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig_tinted);
    let non_transparent = out.as_chunks::<4>().0.iter().filter(|p| p[3] > 25).count();
    assert!(
        non_transparent * 10 < (w * h) as usize,
        "tinted paper snapped to glare patch: {non_transparent} opaque pixels in {cw}x{ch} crop"
    );

    // 4. Large 140x140 solid yellow stamp on white paper keeps its solid center opaque.
    let (lw, lh) = (320u32, 240u32);
    let mut large = vec![255u8; (lw * lh * 4) as usize];
    for y in 50..190 {
        for x in 90..230 {
            let i = ((y * lw + x) * 4) as usize;
            large[i..i + 4].copy_from_slice(&[255, 216, 0, 255]);
        }
    }
    let sig_large = edit::sign::image("large-yellow.png", &encode(lw, lh, &large)).unwrap();
    let (cw, ch, out) = decode_sig_rgba(&sig_large);
    assert_eq!((cw, ch), (148, 148));
    let mid = (((ch / 2) * cw + (cw / 2)) * 4) as usize;
    let mcol = [out[mid], out[mid + 1], out[mid + 2], out[mid + 3]];
    assert!(mcol[3] >= 250 && mcol[0] >= 250 && (212..=220).contains(&mcol[1]) && mcol[2] <= 5, "large solid yellow center eroded to {mcol:?}");
}
#[test]
fn direct_dict_annots_listed_counted_moved_and_redacted() {
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 400 500] >>".to_string(),
        concat!(
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [",
            " null 999 0 R ",
            "<</Type /Annot /Subtype /Link /Rect [100 320 160 280] /Border [0 0 0] ",
            "/A << /Type /Action /S /JavaScript /JS < FEFF0061006c006500720074002800310029 > >> >> ",
            "<</Type /Annot /Subtype /Text /Rect [20 400 44 424] /Contents (TOPSECRET inline note) >> ",
            "5 0 R",
            " ] >>"
        ).to_string(),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        "<< /Type /Annot /Subtype /Link /Rect [200 100 280 120] /A << /S /URI /URI (https://example.org/ind) >> >>".to_string(),
    ]);

    // Inspector counts every valid direct and indirect annotation after null/dangling entries.
    let insp = Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None).unwrap();
    let counts = insp.annotation_counts();
    let count_of = |st: &str| counts.iter().find(|c| c.subtype == st).map(|c| c.count).unwrap_or(0);
    assert_eq!(count_of("Link"), 2, "{counts:?}");
    assert_eq!(count_of("Text"), 1, "{counts:?}");
    assert_eq!(insp.summary().links, 2);

    // Edit links::list and annots::list_all both include direct dictionaries; annots::list keeps only indirect refs.
    let d = open(&bytes);
    let listed_links = edit::links::list(&d, 0).unwrap();
    assert_eq!(listed_links.len(), 2, "{listed_links:?}");
    assert!(listed_links[0].annot.is_none());
    assert_eq!(listed_links[0].kind, "javascript");
    assert!((listed_links[0].rect[0] - 100.0).abs() < 0.05 && (listed_links[0].rect[1] - 180.0).abs() < 0.05);
    assert!((listed_links[0].rect[2] - 160.0).abs() < 0.05 && (listed_links[0].rect[3] - 220.0).abs() < 0.05);
    assert!(listed_links[1].annot.is_some());
    assert_eq!(listed_links[1].kind, "uri");
    assert_eq!(listed_links[1].uri.as_deref(), Some("https://example.org/ind"));

    let all_annots = annots::list_all(&d, 0).unwrap();
    assert_eq!(all_annots.len(), 3, "{all_annots:?}");
    assert_eq!(annots::list(&d, 0).unwrap().len(), 1);

    // Expanding page margins shifts both direct-dictionary and indirect annotation rects.
    let mut expanded = open(&bytes);
    edit::crop::expand_pages(&mut expanded, &[0], [25.0, 0.0, 0.0, 40.0], false).unwrap();
    let moved_links = edit::links::list(&expanded, 0).unwrap();
    assert_eq!(moved_links.len(), 2);
    assert!((moved_links[0].rect[0] - 140.0).abs() < 0.2, "direct link x0 shifted by +40: {:?}", moved_links[0].rect);
    assert!((moved_links[0].rect[1] - 205.0).abs() < 0.2, "direct link y0 shifted by +25: {:?}", moved_links[0].rect);

    // Redaction detects and scrubs secret text inside direct-dictionary annotations.
    let mut redacted = open(&bytes);
    let report = edit::redact::redact(&mut redacted, &[], &[], None, &["TOPSECRET".into()], true).unwrap();
    assert!(report.hidden.iter().any(|h| h.place == "annotation" && h.removed), "{report:?}");
    let saved = redacted.to_bytes(&SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert!(!saved.windows(b"TOPSECRET".len()).any(|w| w == b"TOPSECRET"), "secret text survived in direct annotation");
}
