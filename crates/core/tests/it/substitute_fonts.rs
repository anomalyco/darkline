//! A simple font named but not embedded that isn't one of the standard 14 (Verdana-Bold, as
//! forms and certificates name it; #477): without the system's font of that family, Helvetica
//! drawn in its place was widened to its widths, a `/` into a slab 2.5 times as thick, and its
//! characters' boxes took the widened glyphs' width, overlapping; with the family installed, it
//! was never looked for (opt-in, `READER_TEST_SYSTEM_FONT`, as that needs the font).

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

/// Verdana-Bold's widths, space (32) to `~` (126).
const VERDANA_BOLD: [u32; 95] = [
    342, 402, 587, 867, 711, 1272, 862, 332, 543, 543, 711, 867, 361, 480, 361, 689, 711, 711, 711, 711, 711, 711, 711, 711, 711, 711, 402, 402, 867, 867, 867, 617, 964, 776, 762, 724, 830, 683, 650, 811, 837, 546, 555, 771, 637, 948, 847, 850, 733, 850, 782, 710, 682, 812, 764, 1128, 764, 737, 692, 543, 689, 543, 867, 711, 711, 668, 699, 588, 699, 664, 422, 699, 712, 342, 403, 671, 342, 1058, 712, 687, 699, 699, 497, 593, 456, 712, 650, 979, 669, 651, 597, 711, 543, 711, 867,
];

/// A 600 x 300 page showing `text` (a literal string) at `size` from (100, 60) in a non-embedded
/// WinAnsi TrueType font named `name` with Verdana-Bold's widths, or `name` as it is when it's one
/// of the standard 14.
fn page(name: &str, size: u32, text: &str) -> Vec<u8> {
    let widths = VERDANA_BOLD.map(|w| w.to_string()).join(" ");
    let font = if name == "Helvetica-Bold" {
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_string()
    } else {
        format!("<< /Type /Font /Subtype /TrueType /BaseFont /{name} /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 126 /Widths [{widths}] /FontDescriptor 5 0 R >>")
    };
    let content = format!("BT /F1 {size} Tf 100 60 Td ({text}) Tj ET");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_string(),
        font,
        format!("<< /Type /FontDescriptor /FontName /{name} /Flags 32 /FontBBox [-550 -303 1707 1072] /ItalicAngle 0 /Ascent 1005 /Descent -209 /CapHeight 727 /StemV 176 /FontWeight 700 >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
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

fn render(bytes: Vec<u8>) -> Bitmap {
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

fn inked(b: &Bitmap, x: u32, y: u32) -> bool {
    let i = ((y * b.width + x) * 4) as usize;
    b.data[i..i + 3].iter().any(|&c| c < 128)
}

/// The ink's columns (from, to) in pixels, and its widest run along a row: a stroke's thickness.
fn ink(b: &Bitmap) -> (u32, u32, u32) {
    let (mut x0, mut x1, mut stroke) = (u32::MAX, 0, 0);
    for y in 0..b.height {
        let row: Vec<u32> = (0..b.width).filter(|&x| inked(b, x, y)).collect();
        if let (Some(&a), Some(&z)) = (row.first(), row.last()) {
            (x0, x1, stroke) = (x0.min(a), x1.max(z + 1), stroke.max(z + 1 - a));
        }
    }
    (x0, x1, stroke)
}

// No system has a family of this name: its glyphs are always Helvetica-Bold's.
const ABSENT: &str = "AbsentFamily-Bold";

#[test]
fn a_substitute_glyph_is_centred_in_a_wider_cell_not_widened() {
    // `/` at 200 points: Verdana-Bold gives it 689 units, Helvetica-Bold's is 278.
    let (x0, x1, stroke) = ink(&render(page(ABSENT, 200, "/")));
    let (h0, h1, h_stroke) = ink(&render(page("Helvetica-Bold", 200, "/")));
    assert!(x1 - x0 <= h1 - h0 + 1 && stroke <= h_stroke + 1, "drawn {} wide, {stroke} thick; Helvetica-Bold's {} and {h_stroke}", x1 - x0, h1 - h0);
    // Centred in its cell, 100 to 237.8: Helvetica-Bold's ink shifted by half the 411 units over.
    let shift = (x0 + x1) as f64 / 2.0 - (h0 + h1) as f64 / 2.0;
    assert!((shift - 41.1).abs() < 1.5, "shifted {shift} points");
}

#[test]
fn a_substitute_fonts_characters_keep_their_cells() {
    let doc = Document::from_bytes(page(ABSENT, 24, "16/12/2026 \\(test\\)"), None).unwrap();
    let text = doc.text_page(0).unwrap();
    let chars: Vec<_> = text.chars.iter().filter(|c| !c.synthetic && !c.c.is_whitespace()).collect();
    assert_eq!(chars.iter().map(|c| c.c).collect::<String>(), "16/12/2026(test)");
    let mut end = 100.0_f32;
    for c in &chars {
        let b = c.quad.bbox();
        let width = VERDANA_BOLD[c.c as usize - 32] as f32 * 24.0 / 1000.0;
        assert!((b.x1 - b.x0 - width).abs() < 0.05, "{:?}: {} wide, not {width}", c.c, b.x1 - b.x0);
        assert!(b.x0 >= end - 0.05, "{:?} at {} overlaps what ends at {end}", c.c, b.x0);
        assert!((c.size - 24.0).abs() < 0.05, "{:?} at {} points", c.c, c.size);
        end = b.x1;
    }
}

/// Opt-in (`READER_TEST_SYSTEM_FONT=Verdana-Bold`, or the PostScript name of another installed
/// family the standard 14 don't stand in for: not Arial, Times, Courier, nor a Sans, Serif or Mono):
/// the system's font of that family draws it, every character with its own glyph (none hidden
/// as `.notdef`).
#[cfg(feature = "system-fonts")]
#[test]
fn a_non_embedded_font_the_system_has_is_drawn_with_it() {
    let Some(name) = std::env::var("READER_TEST_SYSTEM_FONT").ok().filter(|n| !n.is_empty()) else {
        return;
    };
    let shown = "AZaz09/\\(&?";
    let installed = render(page(&name, 40, shown));
    assert!(installed.data != render(page(ABSENT, 40, shown)).data, "{name} drawn as Helvetica-Bold, as a font the system lacks is");
    let doc = Document::from_bytes(page(&name, 40, shown), None).unwrap();
    let text = doc.text_page(0).unwrap();
    assert_eq!(text.text().trim(), "AZaz09/(&?");
    for c in text.chars.iter().filter(|c| !c.synthetic) {
        let b = c.quad.bbox();
        let ink = (b.x0.floor() as u32..b.x1.ceil() as u32).any(|x| (b.y0.floor() as u32..b.y1.ceil() as u32).any(|y| inked(&installed, x, y)));
        assert!(ink, "{:?} drew nothing", c.c);
    }
}