//! A shading drawn through a texture (function-based, a mesh, an axial one that stops inside the
//! area painted) took its edge pixels from the opposite edge: the texture repeated, so a clip
//! edge in the middle of a pixel blended the last column with the first. Black to white across
//! a box left a grey line down its white end.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn obj(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

#[test]
fn a_sampled_shadings_edge_pixels_are_its_own_edge() {
    // Two boxes from x = 20.5 to 120.5, black at the left to white at the right: a function-based
    // shading above (pixel rows 40 to 90), a triangle mesh below (rows 120 to 170).
    let mesh = [0, 0, 0, 0, 0, 255, 0, 255, 0, 0, 255, 0, 0, 255, 0, 255, 0, 255, 255, 255, 0, 0, 255, 0];
    let bytes = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Shading << /Sh1 5 0 R /Sh2 7 0 R >> >> /Contents 4 0 R >>"),
        stream("", b"q 20.5 110 100 50 re W n /Sh1 sh Q q 20.5 30 100 50 re W n /Sh2 sh Q"),
        obj("<< /ShadingType 1 /ColorSpace /DeviceGray /Domain [0 1 0 1] /Matrix [100 0 0 50 20.5 110] /Function 6 0 R >>"),
        stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1]", b"{ pop }"),
        stream("/ShadingType 4 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [20.5 120.5 30 80 0 1]", &mesh),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    // The half-covered column at each end: half black over the page, and white.
    let edges = [("function-based", 65), ("mesh", 145)].map(|(kind, y)| (kind, px(&b, 20, y)[0], px(&b, 120, y)[0]));
    assert!(edges.iter().all(|&(_, black, white)| (110..=145).contains(&black) && white >= 250), "(kind, black end, white end): {edges:?}");
}

#[test]
fn calculator_boolean_results_and_half_ties_choose_the_right_color() {
    for expr in ["4 4 eq not", "true true and not", "-6.5 round -6 ne"] {
        // A partial final batch, a branch varying within a batch and a
        // constant predicate. Red would signal a wrong calculator result.
        let program = format!("{{ pop 32 lt {expr} {{ pop 1 0 0 }} {{ {{ 0 1 0 }} {{ 0 0 1 }} ifelse }} ifelse }}");
        let bytes = pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 75 8] /Resources << /Shading << /S 5 0 R >> >> /Contents 4 0 R >>"),
            stream("", b"/S sh"),
            obj("<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 75 0 8] /Function 6 0 R >>"),
            stream("/FunctionType 4 /Domain [0 75 0 8] /Range [0 1 0 1 0 1]", program.as_bytes()),
        ]);
        let doc = Document::from_bytes(bytes, None).unwrap();
        let b = doc.render(&RenderRequest::page(0, 1.0).threads(2), &CancelToken::new()).unwrap();
        assert_eq!(px(&b, 16, 4), [0, 255, 0], "{expr}");
        assert_eq!(px(&b, 70, 4), [0, 0, 255], "{expr}");
    }
}

#[test]
fn unresolved_dashes_cover_only_the_ink_fraction() {
    let bytes = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 60] /Resources << >> /Contents 4 0 R >>"),
        stream("", b"6 w [.01 .03] .007 d 0 55 m 64 55 l S
            [.01 .02 .01] 0 d 0 45 m 64 45 l S
            [0 .02] 0 d 0 35 m 64 35 l S
            1 J 0 25 m 64 25 l S
            0 J [8 8] 0 d 0 15 m 64 15 l S
            [] 0 d 0 5 m 64 5 l S"),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let gray = |x, y| px(&b, x, y)[0];
    assert!((190..=192).contains(&gray(12, 5)));
    assert!((127..=128).contains(&gray(12, 15)));
    assert_eq!(gray(12, 25), 255);
    assert_eq!(gray(12, 35), 0);
    assert_eq!((gray(4, 45), gray(12, 45)), (0, 255));
    assert_eq!(gray(12, 55), 0);
}

#[test]
fn lattice_keeps_flate_recovery_when_the_zlib_header_is_misleading() {
    // A solid red square, in a stored block with a damaged checksum, then
    // in raw DEFLATE whose first two bytes also form a valid zlib header.
    let vertices = [0, 0, 255, 0, 0, 255, 0, 255, 0, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0];
    let bad_checksum = [&[0x78, 1, 1, 20, 0, 235, 255][..], &vertices, &[0; 4]].concat();
    let raw = [&[8, 29, 0, 226, 255][..], &vertices, &[0; 9], &[1, 0, 0, 255, 255]].concat();
    for data in [bad_checksum, raw] {
        let bytes = pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 32 32] /Resources << /Shading << /L 5 0 R >> >> /Contents 4 0 R >>"),
            stream("", b"/L sh"),
            stream("/ShadingType 5 /ColorSpace /DeviceRGB /VerticesPerRow 2 /BitsPerCoordinate 8 /BitsPerComponent 8 /Decode [0 32 0 32 0 1 0 1 0 1] /Filter /FlateDecode", &data),
        ]);
        let doc = Document::from_bytes(bytes, None).unwrap();
        let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        assert_eq!(px(&b, 8, 11), [255, 0, 0]);
    }
}

/// A one-row function-based shading over a (width x height) page whose Type 4 program is
/// sampled in device pixels at 72 dpi.
fn type4_image(program: &str, width: u32, height: u32, color_space: &str, range: &str) -> Bitmap {
    let bytes = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << /Shading << /S 5 0 R >> >> /Contents 4 0 R >>"
        )),
        stream("", b"/S sh"),
        obj(&format!(
            "<< /ShadingType 1 /ColorSpace /{color_space} /Domain [0 {width} 0 {height}] /Function 6 0 R >>"
        )),
        stream(
            &format!("/FunctionType 4 /Domain [0 {width} 0 {height}] /Range [{range}]"),
            program.as_bytes(),
        ),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

#[test]
fn calculator_equivalent_expressions_match_their_plain_spellings() {
    let prelude = "pop cvi 17 exch 4096 mod exch dup mul 1 index add 7 add 4096 mod pop ";
    for (plain, variant) in [("18 lt", "18 ge not"), ("40 gt", "40 le not")] {
        let make = |condition: &str| {
            let program = format!("{{ {prelude}{condition} {{ 1 0 0 }} {{ 0 1 0 }} ifelse }}");
            type4_image(&program, 64, 1, "DeviceRGB", "0 1 0 1 0 1")
        };
        let a = make(plain);
        let b = make(variant);
        assert!(a.data == b.data, "{plain} vs {variant}");
        if plain.starts_with("18") {
            assert_eq!(px(&a, 17, 0), [255, 0, 0]);
            assert_eq!(px(&a, 18, 0), [0, 255, 0]);
        } else {
            assert_eq!(px(&a, 40, 0), [0, 255, 0]);
            assert_eq!(px(&a, 41, 0), [255, 0, 0]);
        }
    }
    for (plain, variant, first, last) in [
        ("10 exch sub 20 div", "10 sub neg 20 div", 128, 13),
        ("1 add 15 div", "-1 sub 15 div", 17, 170),
        ("2 mul 25 div", "dup add 25 div", 0, 184),
    ] {
        let make = |expr: &str| {
            let program = format!("{{ {prelude}{expr} }}");
            type4_image(&program, 10, 1, "DeviceGray", "0 1")
        };
        let a = make(plain);
        let b = make(variant);
        assert!(a.data == b.data, "{plain} vs {variant}");
        assert!(px(&a, 0, 0)[0].abs_diff(first) <= 1, "{plain}: {:?}", px(&a, 0, 0));
        assert!(px(&a, 9, 0)[0].abs_diff(last) <= 1, "{plain}: {:?}", px(&a, 9, 0));
    }
}

#[test]
fn calculator_bounded_integer_recurrence_matches_exact_values() {
    let base = "pop cvi 17 4096 mod exch dup mul 1 index add 13 add 4096 mod exch dup 3 mul 2 index add 5 add 85 xor 4093 mod exch pop exch 1 index dup mul 1 index add exch pop 7 add 4095 and";
    for (which, ending) in [("x", " pop 4095 div"), ("y", " exch pop 4095 div")] {
        let program = format!("{{ {base}{ending} }}");
        let b = type4_image(&program, 64, 1, "DeviceGray", "0 1");
        for i in 0..64u32 {
            let x0 = i;
            let y0 = 17u32;
            let q1 = (x0 * x0 + y0 + 13) % 4096;
            let q2 = ((3 * y0 + q1 + 5) ^ 85) % 4093;
            let q3 = (q2 * q2 + q1 + 7) & 4095;
            let state = if which == "x" { q2 } else { q3 };
            let expected = ((state as f32 / 4095.0) * 255.0 + 0.5) as u8;
            assert_eq!(px(&b, i, 0)[0], expected, "{which} at x {i}");
        }
    }
}

#[test]
fn calculator_bitshift_handles_negative_operands_and_out_of_range_shifts() {
    for (expr, expected) in [
        ("-8 1 bitshift", "-16"),
        ("-7 0 bitshift", "-7"),
        ("-1 31 bitshift", "-2147483648"),
        ("1 32 bitshift", "0"),
        ("7 40 bitshift", "0"),
        ("8 -32 bitshift", "0"),
        ("256 -33 bitshift", "0"),
        ("-16 -32 bitshift", "0"),
    ] {
        let program = format!(
            "{{ pop pop 0 1 {{ pop }} if 0 1 {{ pop }} if {expr} {expected} eq {{ 1 0 0 }} {{ 0 1 0 }} ifelse }}"
        );
        let b = type4_image(&program, 4, 1, "DeviceRGB", "0 1 0 1 0 1");
        assert_eq!(px(&b, 1, 0), [255, 0, 0], "{expr} != {expected}");
    }
}

#[test]
fn separation_tint_transform_receives_the_exact_fractional_tint() {
    let program = "{ dup 0.5 gt { pop 1 0 0 } { pop 0 1 0 } ifelse }";
    let bytes = pdf(&[
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 16] /Resources << /ColorSpace << /Sep [/Separation /Spot /DeviceRGB 5 0 R] >> >> /Contents 4 0 R >>"),
        stream("", b"q /Sep cs 0.5 scn 0 0 64 8 re f Q q /Sep cs 0.6 scn 0 8 64 8 re f Q"),
        stream("/FunctionType 4 /Domain [0 1] /Range [0 1 0 1 0 1]", program.as_bytes()),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let b = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    assert_eq!(px(&b, 32, 11), [0, 255, 0]);
    assert_eq!(px(&b, 32, 4), [255, 0, 0]);
}
