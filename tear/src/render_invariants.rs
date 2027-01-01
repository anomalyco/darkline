//! Rendering invariants across synthetic in-memory PDFs: cache isolation between documents and
//! pages, scaled JPEG decoding and masks, parallel colour conversion and image reduction,
//! quantised shading gradients, lazy CID and system font lookups, threaded determinism, clipped
//! fast paths, transparency groups, blend-mode fallback arrays, tiling patterns, and f64 scale and
//! shading precision. Each action drives the real core; planted faults change the host's PDFs,
//! requests, returned bitmaps or font lookup, never the invariant checks.

use reader_core::fonts::{self, Face};
use reader_core::{Bitmap, CancelToken, Document, ErrorKind, PageTheme, PixelRect, RenderRequest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, g};

const HOST: &str = "render-invariants";
const DEFAULT_BUG: &str = "stale-image-cache";
const NAMED_BUGS: [&str; 17] = [
    "thread-nondeterminism",
    "bm-skip-compatible",
    "isolated-group-backdrop",
    "matte-dropped",
    "zero-len-butt-cap",
    "f32-scale-truncation",
    "font-fallback-drift",
    "clip-leak",
    "degenerate-box-blank",
    "rec709-luminosity-mask",
    "blend-double-rounding",
    "thin-stroke-dropped",
    "jpx-window-dropped",
    "stroke-cull-overdrop",
    "flate-window-shifted",
    "stream-space-dropped",
    "fractional-region-far-edge-clipped",
];
const MAX_STEPS: usize = 14;
const THREADS: [i64; 5] = [0, 1, 2, 4, 8];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
enum DocKind {
    Multi = 0,
    Other = 1,
    Images = 2,
    Clip = 3,
    Trans = 4,
    Precision = 5,
    Fonts = 6,
    Cjk = 7,
    Recovery = 8,
}

const DOCS: [DocKind; 9] = [DocKind::Multi, DocKind::Other, DocKind::Images, DocKind::Clip, DocKind::Trans, DocKind::Precision, DocKind::Fonts, DocKind::Cjk, DocKind::Recovery];

fn plant_code(plant: Option<&str>) -> u8 {
    match plant {
        None => 0,
        Some(DEFAULT_BUG) => 1,
        Some("thread-nondeterminism") => 2,
        Some("bm-skip-compatible") => 3,
        Some("isolated-group-backdrop") => 4,
        Some("matte-dropped") => 5,
        Some("zero-len-butt-cap") => 6,
        Some("f32-scale-truncation") => 7,
        Some("font-fallback-drift") => 8,
        Some("clip-leak") => 9,
        Some("degenerate-box-blank") => 10,
        Some("rec709-luminosity-mask") => 11,
        Some("blend-double-rounding") => 12,
        Some("thin-stroke-dropped") => 13,
        Some("jpx-window-dropped") => 14,
        Some("stroke-cull-overdrop") => 15,
        Some("flate-window-shifted") => 16,
        Some("stream-space-dropped") => 17,
        Some("fractional-region-far-edge-clipped") => 18,
        Some(_) => 19,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    Render { case: usize, night: bool, threads: usize, direct: bool },
    Tiled { case: usize, night: bool, threads: usize },
    ZoomRegion { variant: usize, threads: usize, direct: bool, tight_budget: bool },
    Cancel { case: usize, night: bool, mode: usize },
    Trim { all: bool },
    Reopen { doc: usize },
    TextRender { doc: usize, page: usize, text_first: bool, trim: usize },
    FontProbe { query: usize },
    FractionalRegionEdge { case: usize },
    WarmFonts,
}

fn variant(name: &str, fields: Vec<(&str, tear_host::GenDesc)>) -> tear_host::GenDesc {
    g::object([(name, g::object(fields))])
}

struct Suite;
impl Test for Suite {
    type State = ();
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Rendering invariants: cache isolation, scaled images and masks, parallel colour and reduction determinism, quantised gradients, lazy fonts, clips, transparency, tiling, and f64 precision across synthetic PDFs".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(DEFAULT_BUG.into()),
            ..Default::default()
        }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }
    fn state(&self) {}
    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Action>> {
        let render_cases = render_case_count() as i64;
        let tiled_cases = tiled_count() as i64;
        let parallel_start = tiled_count() as i64;
        let parallel_end = (tiled_count() + parallel_count()) as i64;
        vec![
            Choice::generated(
                "render",
                variant(
                    "Render",
                    vec![
                        ("case", g::int(0, render_cases - 1)),
                        ("night", g::boolean()),
                        ("threads", g::element(THREADS)),
                        ("direct", g::boolean()),
                    ],
                ),
            )
            .weight(14),
            Choice::generated(
                "tiled",
                variant(
                    "Tiled",
                    vec![
                        ("case", g::int(0, tiled_cases - 1)),
                        ("night", g::boolean()),
                        ("threads", g::element(THREADS)),
                    ],
                ),
            )
            .weight(4),
            Choice::generated(
                "zoom-region",
                variant(
                    "ZoomRegion",
                    vec![
                        ("variant", g::int(0, 9)),
                        ("threads", g::element(THREADS)),
                        ("direct", g::boolean()),
                        ("tight_budget", g::boolean()),
                    ],
                ),
            )
            .weight(6),
            Choice::generated(
                "render-parallel",
                variant(
                    "Render",
                    vec![
                        ("case", g::int(parallel_start, parallel_end - 1)),
                        ("night", g::boolean()),
                        ("threads", g::element(vec![2i64, 4, 8])),
                        ("direct", g::boolean()),
                    ],
                ),
            )
            .weight(4),
            Choice::generated(
                "cancel",
                variant(
                    "Cancel",
                    vec![
                        ("case", g::int(0, render_cases - 1)),
                        ("night", g::boolean()),
                        ("mode", g::int(0, 1)),
                    ],
                ),
            )
            .weight(3),
            Choice::generated("trim", variant("Trim", vec![("all", g::boolean())])).weight(3),
            Choice::generated("reopen", variant("Reopen", vec![("doc", g::int(0, DOCS.len() as i64 - 1))])).weight(3),
            Choice::generated(
                "text-render",
                variant(
                    "TextRender",
                    vec![
                        ("doc", g::constant(7i64)),
                        ("page", g::int(0, 1)),
                        ("text_first", g::boolean()),
                        ("trim", g::int(0, 2)),
                    ],
                ),
            )
            .weight(3),
            Choice::generated("font-probe", variant("FontProbe", vec![("query", g::int(0, PROBE_SPECS.len() as i64 - 1))])).weight(4),
            Choice::generated(
                "fractional-region-edge",
                variant("FractionalRegionEdge", vec![("case", g::int(0, 1))]),
            )
            .weight(18),
            Choice::exact(Action::WarmFonts).weight(3),
        ]
    }
    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
    fn check(&self, _w: &World<'_, ()>) -> Result<(), Failure> {
        Ok(())
    }
}

// ---- PDF construction -------------------------------------------------------------------------

fn build_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::with_capacity(objs.len());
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

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

struct PdfBuilder {
    objs: Vec<Vec<u8>>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self { objs: vec![Vec::new(), Vec::new()] }
    }
    fn add(&mut self, body: Vec<u8>) -> usize {
        self.objs.push(body);
        self.objs.len()
    }
    fn add_str(&mut self, body: String) -> usize {
        self.add(body.into_bytes())
    }
    fn stream(&mut self, dict: &str, data: &[u8]) -> usize {
        self.add(stream(dict, data))
    }
    fn reserve(&mut self) -> usize {
        self.add(Vec::new())
    }
    fn set(&mut self, obj: usize, body: Vec<u8>) {
        self.objs[obj - 1] = body;
    }
    fn finish(mut self, pages: &[usize]) -> Vec<u8> {
        let kids: Vec<String> = pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.objs[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
        self.objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()).into_bytes();
        build_pdf(&self.objs)
    }
}

type DocBytesCache = HashMap<(u8, DocKind), Arc<Vec<u8>>>;

fn bytes_for(kind: DocKind, plant: Option<&str>) -> Arc<Vec<u8>> {
    static CACHE: OnceLock<Mutex<DocBytesCache>> = OnceLock::new();
    let key = (plant_code(plant), kind);
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(bytes) = map.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return bytes.clone();
    }
    let bytes = Arc::new(build_doc(kind, plant));
    map.lock().unwrap_or_else(|e| e.into_inner()).insert(key, bytes.clone());
    bytes
}

fn encode_jpeg(w: u16, h: u16, rgb: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut buf, 95);
    enc.encode(rgb, w, h, jpeg_encoder::ColorType::Rgb).expect("encode jpeg");
    buf
}

fn jpeg_256() -> &'static Arc<Vec<u8>> {
    static J: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    J.get_or_init(|| {
        let (w, h) = (256u16, 256u16);
        let mut rgb = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
        for y in 0..h {
            for x in 0..w {
                rgb.push((x & 255) as u8);
                rgb.push((y & 255) as u8);
                rgb.push(((x ^ y) & 127) as u8 + 64);
            }
        }
        Arc::new(encode_jpeg(w, h, &rgb))
    })
}

fn jpeg_red64() -> &'static Arc<Vec<u8>> {
    static J: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    J.get_or_init(|| {
        let (w, h) = (64u16, 64u16);
        let rgb = [128u8, 0, 0].repeat(usize::from(w) * usize::from(h));
        Arc::new(encode_jpeg(w, h, &rgb))
    })
}

fn build_doc(kind: DocKind, plant: Option<&str>) -> Vec<u8> {
    match kind {
        DocKind::Multi => build_multi(plant),
        DocKind::Other => build_other(plant),
        DocKind::Images => build_images(plant),
        DocKind::Clip => build_clip(plant),
        DocKind::Trans => build_trans(plant),
        DocKind::Precision => build_precision(plant),
        DocKind::Fonts => build_fonts(),
        DocKind::Cjk => build_cjk(),
        DocKind::Recovery => build_recovery(plant),
    }
}

fn build_recovery(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let clip = if plant == Some("degenerate-box-blank") { "0 0 0 0 re W n " } else { "" };

    // Page 0: zero-area /MediaBox falls back to US Letter (612x792).
    let c0 = b.stream("", format!("{clip}1 0 0 rg 100 100 200 200 re f").as_bytes());
    let p0 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 0 0] /Contents {c0} 0 R /Resources << >> >>"));

    // Page 1: zero-area /CropBox falls back to /MediaBox (80x60).
    let c1 = b.stream("", format!("{clip}0 1 0 rg 10 10 60 40 re f").as_bytes());
    let p1 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 80 60] /CropBox [0 0 0 0] /Contents {c1} 0 R /Resources << >> >>"));

    // Page 2: disjoint /CropBox falls back to /MediaBox (60x80).
    let c2 = b.stream("", format!("{clip}0 0 1 rg 10 10 40 60 re f").as_bytes());
    let p2 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 60 80] /CropBox [60 80 120 160] /Contents {c2} 0 R /Resources << >> >>"));

    // Page 3: JBIG2 symbol dictionary with repeated zero-length export runs alongside a valid rect.
    const BAD_JBIG2: &[u8] = &[
        0, 0, 0, 0, 48, 0, 1, 0, 0, 0, 19,
        0, 0, 0, 64, 0, 0, 0, 64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 26,
        0, 0, 3, 0xff, 0xfd, 0xff, 2, 0xfe, 0xfe, 0xfe,
        0, 0, 0, 1, 0, 0, 0, 1,
        0x94, 0xa8, 0xba, 0x7f, 0xff, 0x7f, 0xff, 0xac,
    ];
    let jb = b.stream("/Type /XObject /Subtype /Image /Width 64 /Height 64 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /JBIG2Decode", BAD_JBIG2);
    let c3 = b.stream("", b"1 0 0 rg 8 8 24 24 re f q 16 0 0 16 40 40 cm /J Do Q");
    let p3 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Contents {c3} 0 R /Resources << /XObject << /J {jb} 0 R >> >> >>"));

    // Page 4: repeated Form XObject referencing an oversized indirect /BBox array.
    let mut bbox = String::from("[0 0 1 1 ");
    bbox.push_str(&"0 ".repeat(4000));
    bbox.push_str("/X]");
    let bbox_obj = b.add_str(bbox);
    let form = b.stream(&format!("/Type /XObject /Subtype /Form /BBox {bbox_obj} 0 R /Resources << >>"), b"");
    let mut body4 = b"0 0 1 rg 8 8 24 24 re f\n".to_vec();
    body4.extend_from_slice(b"/F Do ".repeat(500).as_slice());
    let c4 = b.stream("", &body4);
    let p4 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Contents {c4} 0 R /Resources << /XObject << /F {form} 0 R >> >> >>"));

    // Page 5: 4-level 16-way Type 3 stitching-function DAG (65,536 paths, 5 distinct objects).
    let fanout = 16usize;
    let bounds: String = (1..fanout).map(|i| format!("{:.4}", i as f64 / fanout as f64)).collect::<Vec<_>>().join(" ");
    let encode = "0 1 ".repeat(fanout);
    let mut next_fn = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0.25] /C1 [0.75] /N 1 >>".into());
    for _ in 0..4 {
        let refs = format!("{next_fn} 0 R ").repeat(fanout);
        next_fn = b.add_str(format!("<< /FunctionType 3 /Domain [0 1] /Functions [{refs}] /Bounds [{bounds}] /Encode [{encode}] >>"));
    }
    let sh = b.add_str(format!("<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 64 0] /Function {next_fn} 0 R /Extend [true true] >>"));
    let c5 = b.stream("", b"/S sh");
    let p5 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Contents {c5} 0 R /Resources << /Shading << /S {sh} 0 R >> >> >>"));

    // Page 6: horizontal whitespace between `stream` and its EOL (space+LF on the page stream,
    // spaces+tab+CRLF on a Form XObject). Planted bug `stream-space-dropped` breaks the stream
    // separator so the page renders blank.
    let form_sep: &[u8] = if plant == Some("stream-space-dropped") { b"BAD" } else { b"  \t\r\n" };
    let form_body = b"1 0 1 rg 8 8 48 48 re f";
    let mut form_obj = format!("<< /Type /XObject /Subtype /Form /BBox [0 0 64 64] /Resources << >> /Length {} >>\nstream", form_body.len()).into_bytes();
    form_obj.extend_from_slice(form_sep);
    form_obj.extend_from_slice(form_body);
    form_obj.extend_from_slice(b"\nendstream");
    let form6 = b.add(form_obj);

    let c6_sep: &[u8] = if plant == Some("stream-space-dropped") { b"BAD" } else { b" \n" };
    let c6_body = b"/F6 Do";
    let mut c6_obj = format!("<< /Length {} >>\nstream", c6_body.len()).into_bytes();
    c6_obj.extend_from_slice(c6_sep);
    c6_obj.extend_from_slice(c6_body);
    c6_obj.extend_from_slice(b"\nendstream");
    let c6 = b.add(c6_obj);
    let p6 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Contents {c6} 0 R /Resources << /XObject << /F6 {form6} 0 R >> >> >>"));

    b.finish(&[p0, p1, p2, p3, p4, p5, p6])
}

fn build_multi(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let content0 = b.stream("", b"q 48 0 0 48 8 8 cm /Im0 Do Q");
    let content_rep = b.stream(
        "",
        b"q 28 0 0 28 2 34 cm /Im0 Do Q q 28 0 0 28 34 34 cm /Im0 Do Q q 28 0 0 28 2 2 cm /Im0 Do Q q 28 0 0 28 34 2 cm /Im0 Do Q",
    );
    let content_plain = b.stream("", b"q 32 0 0 32 16 16 cm /Im0 Do Q");
    let image_indexed = b.reserve();
    let mut rgb_data = Vec::new();
    for y in 0..4u32 {
        for x in 0..4u32 {
            rgb_data.push((x * 60 + 20) as u8);
            rgb_data.push((y * 60 + 20) as u8);
            rgb_data.push(((x + y) * 40 + 30).min(255) as u8);
        }
    }
    let image_rgb = b.stream("/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8", &rgb_data);
    let content_tr = b.stream("", b"q /T gs 32 0 0 32 16 16 cm /Im0 Do Q");
    let tr_fn = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>".into());
    let tr_gs = b.add_str(format!("<< /Type /ExtGState /TR {tr_fn} 0 R >>"));
    b.set(
        image_indexed,
        stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /CS0 /BitsPerComponent 8", &[0, 0, 0, 0]),
    );
    let palette1 = if plant == Some(DEFAULT_BUG) { "FF0000" } else { "0000FF" };
    let pages = [
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /ColorSpace << /CS0 [/Indexed /DeviceRGB 0 <FF0000>] >> /XObject << /Im0 {image_indexed} 0 R >> >> /Contents {content0} 0 R >>"
        ),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /ColorSpace << /CS0 [/Indexed /DeviceRGB 0 <{palette1}>] >> /XObject << /Im0 {image_indexed} 0 R >> >> /Contents {content0} 0 R >>"
        ),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 {image_rgb} 0 R >> >> /Contents {content_rep} 0 R >>"
        ),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 {image_rgb} 0 R >> >> /Contents {content_plain} 0 R >>"
        ),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 {image_rgb} 0 R >> /ExtGState << /T {tr_gs} 0 R >> >> /Contents {content_tr} 0 R >>"
        ),
    ];
    let mut page_ids = Vec::new();
    for p in pages {
        page_ids.push(b.add_str(p));
    }
    b.finish(&page_ids)
}

fn build_other(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let content = b.stream("", b"q 40 0 0 40 4 4 cm /Im0 Do Q");
    let _pad0 = b.add_str("null".into());
    let _pad1 = b.add_str("null".into());
    let image = b.reserve();
    let pixels: Vec<u8> = if plant == Some(DEFAULT_BUG) {
        [255u8, 0, 255].repeat(4)
    } else {
        [0u8, 255, 0].repeat(4)
    };
    b.set(image, stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8", &pixels));
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 48 48] /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>"
    ));
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 48 48] /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.finish(&[p0, p1])
}

fn build_images(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    // Page 0: 256x256 JPEG for scaled IDCT.
    let p0_img = b.stream(
        "/Type /XObject /Subtype /Image /Width 256 /Height 256 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        jpeg_256(),
    );
    let p0_content = b.stream("", b"q 256 0 0 256 0 0 cm /Im0 Do Q");
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 256 256] /Resources << /XObject << /Im0 {p0_img} 0 R >> >> /Contents {p0_content} 0 R >>"
    ));
    // Page 1: 64x64 JPEG with an SMask carrying a matte.
    let mask_dict = if plant == Some("matte-dropped") {
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8"
    } else {
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8 /Matte [0 0 0]"
    };
    let p1_mask = b.stream(mask_dict, &vec![128u8; 64 * 64]);
    let p1_img = b.stream(
        &format!("/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /SMask {p1_mask} 0 R"),
        jpeg_red64(),
    );
    let p1_content = b.stream("", b"q 64 0 0 64 0 0 cm /Im0 Do Q");
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 {p1_img} 0 R >> >> /Contents {p1_content} 0 R >>"
    ));
    // Page 2: 2 px red/white striped 4:4:4 JPEG with a white colour-key /Mask
    // over a blue backdrop, exercising the full-resolution DCT decode guard.
    static STRIPED_JPG: OnceLock<Vec<u8>> = OnceLock::new();
    let sjpg = STRIPED_JPG.get_or_init(|| {
        let mut keyed = Vec::with_capacity(64 * 64 * 3);
        for _y in 0..64 {
            for x in 0..64 {
                if (x / 2) % 2 == 0 {
                    keyed.extend_from_slice(&[255, 0, 0]);
                } else {
                    keyed.extend_from_slice(&[255, 255, 255]);
                }
            }
        }
        let mut buf = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, 100);
        enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
        enc.encode(&keyed, 64, 64, jpeg_encoder::ColorType::Rgb).expect("encode striped jpeg");
        buf
    });
    let p2_img = b.stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Mask [200 255 200 255 200 255]",
        sjpg,
    );
    let p2_content = b.stream("", b"0 0 1 rg 0 0 64 64 re f q 64 0 0 64 0 0 cm /Im0 Do Q");
    let p2 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 {p2_img} 0 R >> >> /Contents {p2_content} 0 R >>"
    ));
    // Page 3: 600x460 CMYK image (above the parallel ICC threshold).
    let (cw, ch) = (600usize, 460usize);
    let mut cmyk = Vec::with_capacity(cw * ch * 4);
    for y in 0..ch {
        for x in 0..cw {
            cmyk.extend_from_slice(&[(x & 255) as u8, (y & 255) as u8, ((x + y) & 255) as u8, ((x * 3) & 127) as u8]);
        }
    }
    let p3_img = b.stream(
        "/Type /XObject /Subtype /Image /Width 600 /Height 460 /ColorSpace /DeviceCMYK /BitsPerComponent 8",
        &cmyk,
    );
    let p3_content = b.stream("", b"q 600 0 0 460 0 0 cm /Im0 Do Q");
    let p3 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 460] /Resources << /XObject << /Im0 {p3_img} 0 R >> >> /Contents {p3_content} 0 R >>"
    ));
    // Page 4: 820x660 grey image with an SMask, for parallel grid reduction.
    let (gw, gh) = (820usize, 660usize);
    let mut gray = Vec::with_capacity(gw * gh);
    let mut alpha = Vec::with_capacity(gw * gh);
    for y in 0..gh {
        for x in 0..gw {
            gray.push(((x * 3 + y * 5) ^ (x >> 1)) as u8);
            alpha.push(((x * 255 / (gw - 1)) as u8).wrapping_add((y & 31) as u8));
        }
    }
    let p4_mask = b.stream(
        "/Type /XObject /Subtype /Image /Width 820 /Height 660 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &alpha,
    );
    let p4_img = b.stream(
        &format!("/Type /XObject /Subtype /Image /Width 820 /Height 660 /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask {p4_mask} 0 R"),
        &gray,
    );
    let p4_content = b.stream("", b"q 820 0 0 660 0 0 cm /Im0 Do Q");
    let p4 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 820 660] /Resources << /XObject << /Im0 {p4_img} 0 R >> >> /Contents {p4_content} 0 R >>"
    ));
    // Page 5: 820x660 RGB image, for parallel grid reduction.
    let (rw, rh) = (820usize, 660usize);
    let mut rgb = Vec::with_capacity(rw * rh * 3);
    for y in 0..rh {
        for x in 0..rw {
            rgb.push(((x * 7 + y * 3) & 255) as u8);
            rgb.push(((x ^ y) & 255) as u8);
            rgb.push((((x + y) * 5) & 255) as u8);
        }
    }
    let p5_img = b.stream(
        "/Type /XObject /Subtype /Image /Width 820 /Height 660 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &rgb,
    );
    let p5_content = b.stream("", b"q 820 0 0 660 0 0 cm /Im0 Do Q");
    let p5 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 820 660] /Resources << /XObject << /Im0 {p5_img} 0 R >> >> /Contents {p5_content} 0 R >>"
    ));
    // Page 6: quantised CMYK and Separation axial and radial shadings.
    let f_cmyk = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 0 0 0] /N 1 >>".into());
    let f_sep = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 0 0 0] /N 1 >>".into());
    let f_tint = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >>".into());
    let sh_a = b.add_str(format!(
        "<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 120 80 120] /Function {f_cmyk} 0 R /Extend [true true] >>"
    ));
    let sh_rc = b.add_str(format!(
        "<< /ShadingType 3 /ColorSpace /DeviceCMYK /Coords [120 120 0 120 120 35] /Function {f_cmyk} 0 R /Extend [true true] >>"
    ));
    let sh_s = b.add_str(format!(
        "<< /ShadingType 2 /ColorSpace [/Separation /Ink /DeviceCMYK {f_sep} 0 R] /Coords [0 40 80 40] /Function {f_tint} 0 R /Extend [true true] >>"
    ));
    let sh_sr = b.add_str(format!(
        "<< /ShadingType 3 /ColorSpace [/Separation /Ink /DeviceCMYK {f_sep} 0 R] /Coords [120 40 0 120 40 35] /Function {f_tint} 0 R /Extend [true true] >>"
    ));
    let p6_content = b.stream(
        "",
        b"q 0 80 80 80 re W n /ShA sh Q q 80 80 80 80 re W n /ShRc sh Q q 0 0 80 80 re W n /ShS sh Q q 80 0 80 80 re W n /ShSr sh Q",
    );
    let p6 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 160 160] /Resources << /Shading << /ShA {sh_a} 0 R /ShRc {sh_rc} 0 R /ShS {sh_s} 0 R /ShSr {sh_sr} 0 R >> >> /Contents {p6_content} 0 R >>"
    ));
    // Page 7: odd-dimension 1025x1027 tiled (128x128) RGB JPEG 2000 with 1-px stripes across the
    // (512, 512) tile boundary and odd-sized right/bottom edge tiles.
    static TILED_JPX: &[u8] = include_bytes!("../../crates/core/tests/fixtures/jpx-1025x1027-tiled.j2k");
    let p7_img = b.stream(
        "/Type /XObject /Subtype /Image /Width 1025 /Height 1027 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode",
        TILED_JPX,
    );
    let p7_ops: &[u8] = if plant == Some("jpx-window-dropped") {
        b""
    } else {
        b"q 1025 0 0 1027 0 0 cm /Im0 Do Q"
    };
    let p7_content = b.stream("", p7_ops);
    let p7 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1025 1027] /Resources << /XObject << /Im0 {p7_img} 0 R >> >> /Contents {p7_content} 0 R >>"
    ));
    // Page 8: long undashed open and closed polylines (exercising off-tile subpath/segment stroke
    // culling) plus Form XObjects with normal and inverted /BBox crossing and missing tiles.
    let mut poly = String::from("0 0 0 RG 2 w 0 j 4 M ");
    if plant != Some("stroke-cull-overdrop") {
        for i in 0..320u32 {
            let x = f64::from(i) * 0.8;
            let y = 128.0 + ((f64::from(i) * 0.17).sin() * 90.0);
            if i == 0 {
                poly.push_str(&format!("{x:.2} {y:.2} m "));
            } else {
                poly.push_str(&format!("{x:.2} {y:.2} l "));
            }
        }
        // Closed polyline whose start vertex is near the corner (outside interior tiles).
        for i in 0..200u32 {
            let a = f64::from(i) * std::f64::consts::TAU / 200.0;
            let x = 128.0 + a.cos() * 110.0;
            let y = 128.0 + a.sin() * 110.0;
            if i == 0 {
                poly.push_str(&format!("{x:.2} {y:.2} m "));
            } else {
                poly.push_str(&format!("{x:.2} {y:.2} l "));
            }
        }
        poly.push_str("h S ");
    }
    let fm_vis = b.stream("/Type /XObject /Subtype /Form /BBox [0 0 40 40] /Resources << >>", b"0.8 0.1 0.2 rg 4 4 32 32 re f");
    let fm_inv = b.stream("/Type /XObject /Subtype /Form /BBox [40 40 0 0] /Resources << >>", b"0.1 0.6 0.3 rg 4 4 32 32 re f");
    poly.push_str("q 1 0 0 1 16 16 cm /Fv Do Q q 1 0 0 1 80 80 cm /Fi Do Q q 1 0 0 1 200 200 cm /Fv Do Q");
    let p8_content = b.stream("", poly.as_bytes());
    let p8 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 256 256] /Resources << /XObject << /Fv {fm_vis} 0 R /Fi {fm_inv} 0 R >> >> /Contents {p8_content} 0 R >>"
    ));
    // Page 9: 1024x1024 FlateDecode RGB image with matching FlateDecode /SMask (above the 1 MP
    // scanline-window threshold).
    static FLATE_PAIR: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    let (f_rgb, f_mask) = FLATE_PAIR.get_or_init(|| {
        use std::io::Write;
        let (w, h) = (1024usize, 1024usize);
        let mut rgb = vec![30u8; w * h * 3];
        let mut mask = vec![0u8; w * h];
        for y in 200..360 {
            for x in 200..360 {
                let i = (y * w + x) * 3;
                rgb[i] = ((x * 5) & 255) as u8;
                rgb[i + 1] = ((y * 7) & 255) as u8;
                rgb[i + 2] = (((x ^ y) * 3) & 255) as u8;
                mask[y * w + x] = 180;
            }
        }
        let enc = |data: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(data).expect("zlib write");
            z.finish().expect("zlib finish")
        };
        (enc(&rgb), enc(&mask))
    });
    let p9_mask = b.stream(
        "/Type /XObject /Subtype /Image /Width 1024 /Height 1024 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        f_mask,
    );
    let p9_img = b.stream(
        &format!("/Type /XObject /Subtype /Image /Width 1024 /Height 1024 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /SMask {p9_mask} 0 R"),
        f_rgb,
    );
    let p9_content = b.stream("", b"q 1024 0 0 1024 0 0 cm /Im0 Do Q");
    let p9 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1024 1024] /Resources << /XObject << /Im0 {p9_img} 0 R >> >> /Contents {p9_content} 0 R >>"
    ));
    // Page 10: /Rotate 90 page with the tiled 1025x1027 JPX (guards reduced-image sampling phase
    // on rotated direct tiles).
    let p10 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1025 1027] /Rotate 90 /Resources << /XObject << /Im0 {p7_img} 0 R >> >> /Contents {p7_content} 0 R >>"
    ));
    // Page 11: one-axis reduction (reduced in x, enlarged in y) of the tiled 1025x1027 JPX.
    let p11_content = b.stream("", b"q 600 0 0 1200 0 0 cm /Im0 Do Q");
    let p11 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 1200] /Resources << /XObject << /Im0 {p7_img} 0 R >> >> /Contents {p11_content} 0 R >>"
    ));
    // Page 12: 1200-point 9 pt wide round-join polyline (guards preserving the full path's
    // stroke-expansion mode when trimming off-tile segments).
    let mut wide = String::from("0.2 0.3 0.7 RG 9 w 1 j 1 J ");
    for i in 0..1200u32 {
        let x = f64::from(i) * 0.4;
        let y = 160.0 + (f64::from(i) * 0.03).sin() * 110.0;
        if i == 0 {
            wide.push_str(&format!("{x:.2} {y:.2} m "));
        } else {
            wide.push_str(&format!("{x:.2} {y:.2} l "));
        }
    }
    wide.push('S');
    let p12_content = b.stream("", wide.as_bytes());
    let p12 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 480 320] /Resources << >> /Contents {p12_content} 0 R >>"
    ));
    b.finish(&[p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11, p12])
}

fn build_clip(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    // Page 0: nested W and W* ring clip with a Form, alpha, shading and dashed stroke.
    let alpha_gs = b.add_str("<< /Type /ExtGState /ca 0.5 /CA 0.5 >>".into());
    let form = b.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /ExtGState << /A {alpha_gs} 0 R >> >>"),
        b"q 12 70 16 16 re W n /A gs 1 0 0 rg 0 0 100 100 re f Q",
    );
    let sh_fn = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0 0 1] /C1 [0 0 1] /N 1 >>".into());
    let sh = b.add_str(format!(
        "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [63 0 90 0] /Function {sh_fn} 0 R /Extend [true true] >>"
    ));
    let ring_clip = if plant == Some("clip-leak") {
        String::new()
    } else {
        "10 10 80 80 re 50 30 m 61.0457 30 70 38.9543 70 50 c 70 61.0457 61.0457 70 50 70 c 38.9543 70 30 61.0457 30 50 c 30 38.9543 38.9543 30 50 30 c h W* n ".to_string()
    };
    let content0 = format!(
        "q 10 10 80 80 re W n {ring_clip}0 1 0 rg 0 0 100 100 re f Q q 12 70 16 16 re W n /Fm Do Q q 72 30 15 40 re W n /Sh sh Q 0 0 0 RG 1 w [4 3] 0 d 10 30 m 90 30 l S 1 J 12 w 1 0 0 RG 75.5 55.5 m 75.5 55.5 l S 0 0 1 rg 2 2 8 8 re f"
    );
    let c0 = b.stream("", content0.as_bytes());
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Fm {form} 0 R >> /Shading << /Sh {sh} 0 R >> >> /Contents {c0} 0 R >>"
    ));
    // Page 1: degenerate zero-length strokes with cap styles.
    let cap_content = if plant == Some("zero-len-butt-cap") {
        "1 0 0 RG 12 w 0 J 25.5 25.5 m 25.5 25.5 l S 0 J 25.5 75.5 m 25.5 75.5 h S 2 J 75.5 25.5 m 75.5 25.5 l S 0 J 75.5 75.5 m 75.5 75.5 h S 0 J 50.5 25.5 m 50.5 25.5 l S 2 J 50.5 75.5 m 50.5 75.5 l S"
    } else {
        "1 0 0 RG 12 w 0 J 25.5 25.5 m 25.5 25.5 l S 1 J 25.5 75.5 m 25.5 75.5 h S 2 J 75.5 25.5 m 75.5 25.5 l S 0 J 75.5 75.5 m 75.5 75.5 h S 1 J 50.5 25.5 m 50.5 25.5 l S 2 J 50.5 75.5 m 50.5 75.5 l S"
    };
    let c1 = b.stream("", cap_content.as_bytes());
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents {c1} 0 R >>"
    ));
    // Page 2: richer alternating W/W* curved and polygonal clip stack.
    let rich_gs = b.add_str("<< /Type /ExtGState /ca 0.75 /CA 0.75 >>".into());
    let rich_form = b.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 120 120] /Resources << /ExtGState << /R << /ca 0.5 /CA 0.5 >> >> >>",
        b"/R gs 1 1 0 rg 30 30 m 90 30 l 60 90 l h f",
    );
    let rich_sh_fn = b.add_str("<< /FunctionType 2 /Domain [0 1] /C0 [0 1 1] /C1 [0 0 1] /N 1 >>".into());
    let rich_sh = b.add_str(format!(
        "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [20 0 100 0] /Function {rich_sh_fn} 0 R /Extend [true true] >>"
    ));
    let content2 = "q 10 10 100 100 re W n 80 20 m 110 60 l 80 100 l 50 60 l h W n 50 20 m 90 20 90 100 50 100 c 20 100 20 20 50 20 c W* n 0.9 0.2 0.1 rg 0 0 120 120 re f Q q 20 20 60 60 re W n 0.1 0.8 0.3 rg 0 0 120 120 re f Q /Rich gs /Fm Do q 20 80 80 30 re W n /Sh sh Q 0 0 0 RG 1.5 w [3 2] 0 d 10 30 m 110 30 l S 1 J 60.5 60.5 m 60.5 60.5 l S 0.2 0.2 0.2 rg 2 2 6 6 re f";
    let c2 = b.stream("", content2.as_bytes());
    let p2 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 120] /Resources << /ExtGState << /Rich {rich_gs} 0 R >> /XObject << /Fm {rich_form} 0 R >> /Shading << /Sh {rich_sh} 0 R >> >> /Contents {c2} 0 R >>"
    ));
    // Page 3: dense self-overlapping nonzero and even-odd fills.
    let mut dense = String::new();
    for (pass, color) in ["0.9 0.2 0.1 rg ", "0.1 0.4 0.9 rg "].into_iter().enumerate() {
        dense.push_str(color);
        for i in 0..48u32 {
            let x = f64::from((i * 7) % 48);
            let y = f64::from((i * 11) % 48);
            dense.push_str(&format!("{x:.1} {y:.1} m {:.1} {:.1} l {:.1} {:.1} l h ", x + 16.0, y + 3.0, x + 3.0, y + 16.0));
        }
        dense.push_str(if pass == 0 { "f " } else { "f* " });
    }
    let c3 = b.stream("", dense.as_bytes());
    let p3 = b.add_str(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Contents {c3} 0 R >>"));
    b.finish(&[p0, p1, p2, p3])
}

fn build_trans(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    // Page 0: non-isolated group with Multiply and outer ca 0.5 over yellow.
    let mul_gs = b.add_str("<< /Type /ExtGState /BM /Multiply >>".into());
    let isolated = if plant == Some("isolated-group-backdrop") { "true" } else { "false" };
    let group0 = b.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 120 80] /Group << /S /Transparency /CS /DeviceRGB /I {isolated} /K false >> /Resources << /ExtGState << /Mul {mul_gs} 0 R >> >>"),
        b"/Mul gs 0 1 1 rg 0 0 120 80 re f",
    );
    let half_gs = b.add_str("<< /Type /ExtGState /ca 0.5 /CA 0.5 >>".into());
    let c0 = b.stream("", b"1 1 0 rg 0 0 120 80 re f q /Half gs /G Do Q");
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 80] /Resources << /ExtGState << /Half {half_gs} 0 R >> /XObject << /G {group0} 0 R >> >> /Contents {c0} 0 R >>"
    ));
    // Page 1: non-isolated group with a luminosity soft mask and inner Screen blend.
    let mask_form = b.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 40] /Group << /S /Transparency /CS /DeviceGray >>",
        b"1 g 0 0 50 40 re f 0.5 g 50 0 50 40 re f",
    );
    let screen_gs = b.add_str("<< /Type /ExtGState /BM /Screen >>".into());
    let inner_group = b.stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 40] /Group << /S /Transparency /I false /K false >> /Resources << /ExtGState << /Scr {screen_gs} 0 R >> >>"),
        b"/Scr gs 0.5 0.5 0.5 rg 0 0 100 40 re f",
    );
    let soft_gs = b.add_str(format!(
        "<< /Type /ExtGState /BM /Normal /SMask << /Type /Mask /S /Luminosity /G {mask_form} 0 R /BC [0] >> >>"
    ));
    let c1 = b.stream("", b"0.5 0.2 0 rg 0 0 100 40 re f q /M gs /G Do Q");
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 40] /Resources << /ExtGState << /M {soft_gs} 0 R >> /XObject << /G {inner_group} 0 R >> >> /Contents {c1} 0 R >>"
    ));
    // Page 2: blend-mode fallback arrays.
    let bm_a = b.add_str("<< /Type /ExtGState /BM [/NoSuchMode /Multiply] >>".into());
    let bm_b_array = if plant == Some("bm-skip-compatible") { "[/NoSuchMode /Multiply]" } else { "[/NoSuchMode /Compatible /Multiply]" };
    let bm_b = b.add_str(format!("<< /Type /ExtGState /BM {bm_b_array} >>"));
    let bm_c = b.add_str("<< /Type /ExtGState /BM /Normal >>".into());
    let c2 = b.stream(
        "",
        b"1 0.5 0.5 rg 0 0 90 20 re f /A gs 0.5 1 0.5 rg 0 0 30 20 re f /B gs 0.5 1 0.5 rg 30 0 30 20 re f /C gs 0.5 1 0.5 rg 60 0 30 20 re f",
    );
    let p2 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 90 20] /Resources << /ExtGState << /A {bm_a} 0 R /B {bm_b} 0 R /C {bm_c} 0 R >> >> /Contents {c2} 0 R >>"
    ));
    // Page 3: 1x1 curved tiling cell enlarged 100x.
    let curve_cell = b.stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Matrix [100 0 0 100 0 0] /Resources << >>",
        b"1 0 0 rg 0 0 m 0.25 1 0.75 1 1 0 c h f",
    );
    let c3 = b.stream("", b"0 0 1 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f");
    let p3 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Pattern << /P {curve_cell} 0 R >> >> /Contents {c3} 0 R >>"
    ));
    // Page 4: 60 nested opaque triangles in one tiling cell.
    let mut nested = String::new();
    for i in 0..60 {
        let m = i as f64 * 0.4;
        let c = if i % 2 == 0 { "1 0 0" } else { "0 1 0" };
        nested.push_str(&format!("{c} rg {m:.2} {m:.2} m {:.2} {m:.2} l 50 {:.2} l h f ", 100.0 - m, 100.0 - m));
    }
    let nested_cell = b.stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 100 100] /XStep 100 /YStep 100 /Resources << >>",
        nested.as_bytes(),
    );
    let c4 = b.stream("", b"/Pattern cs /P scn 0 0 64 64 re f");
    let p4 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /Pattern << /P {nested_cell} 0 R >> >> /Contents {c4} 0 R >>"
    ));
    // Page 5: extremely anisotropic single-row/single-column tiling cell.
    let aniso_cell = b.stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Matrix [0.000001 0 0 1000000 0 0] /Resources << >>",
        b"1 0 0 rg 0 0 m 1 0 l 0 1 l h f",
    );
    let c5 = b.stream("", b"/Pattern cs /P scn 0 0 64 64 re f");
    let p5 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /Pattern << /P {aniso_cell} 0 R >> >> /Contents {c5} 0 R >>"
    ));
    // Page 6: DeviceRGB luminosity soft mask (ISO 32000-1 §11.5.3, §10.3.2).
    let (lum_ops, lum_bc) = if plant == Some("rec709-luminosity-mask") {
        (
            "0.2126 0.2126 0.2126 rg 0 0 20 20 re f 0.7152 0.7152 0.7152 rg 20 0 20 20 re f 0.0722 0.0722 0.0722 rg 40 0 20 20 re f",
            "[0.7152 0.7152 0.7152]",
        )
    } else {
        (
            "1 0 0 rg 0 0 20 20 re f 0 1 0 rg 20 0 20 20 re f 0 0 1 rg 40 0 20 20 re f",
            "[0 1 0]",
        )
    };
    let lum_form = b.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 60 20] /Group << /S /Transparency /CS /DeviceRGB >>",
        lum_ops.as_bytes(),
    );
    let c6 = b.stream("", b"q /M gs 0 0 0 rg 0 0 80 20 re f Q");
    let p6 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 80 20] /Resources << /ExtGState << /M << /SMask << /Type /Mask /S /Luminosity /G {lum_form} 0 R /BC {lum_bc} >> >> >> >> /Contents {c6} 0 R >>"
    ));
    // Page 7: separable blend modes over a translucent backdrop in an isolated group.
    let bg_mul = if plant == Some("blend-double-rounding") { "0.56" } else { "0.519608" };
    let blend_ops = format!(
        "q /BG gs {bg_mul} {bg_mul} {bg_mul} rg 0 0 20 20 re f 0.980392 0.980392 0.980392 rg 20 0 20 20 re f Q \
         q /MUL gs 0.2 0.2 0.2 rg 0 0 20 20 re f Q q /DIF gs 0.2 0.2 0.2 rg 20 0 20 20 re f Q"
    );
    let blend_form = b.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 40 20] /Group << /S /Transparency /I true /CS /DeviceRGB >> /Resources << /ExtGState << /BG << /ca 0.4 >> /MUL << /ca 1 /BM /Multiply >> /DIF << /ca 1 /BM /Difference >> >> >>",
        blend_ops.as_bytes(),
    );
    let c7 = b.stream("", b"/G Do");
    let p7 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 40 20] /Resources << /XObject << /G {blend_form} 0 R >> >> /Contents {c7} 0 R >>"
    ));
    b.finish(&[p0, p1, p2, p3, p4, p5, p6, p7])
}

fn build_precision(plant: Option<&str>) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let c0 = b.stream("", b"0.2 0.4 0.6 rg 0 0 14400 14400 re f");
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /Contents {c0} 0 R >>"
    ));
    let f_type4 = b.stream(
        "/FunctionType 4 /Domain [0 4 0 1] /Range [0 1]",
        b"{ pop pop 1.0000000001 1.0 sub 10000000000 mul }",
    );
    let sh = b.add_str(format!(
        "<< /ShadingType 1 /ColorSpace /DeviceGray /Domain [0 4 0 1] /Function {f_type4} 0 R >>"
    ));
    let c1 = b.stream("", b"/Sh sh");
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 1] /Resources << /Shading << /Sh {sh} 0 R >> >> /Contents {c1} 0 R >>"
    ));
    // Page 2: subpixel-width curved strokes must preserve their geometric coverage.
    let width = if plant == Some("thin-stroke-dropped") { "0.08" } else { "0.2" };
    let mut loops = format!("{width} w 0 0 0 RG 1 j\n");
    for i in 0..100 {
        let x = 100 + i * 8;
        loops.push_str(&format!("{x} 500 m {} 540 {} 540 {} 500 c\n", x + 1, x + 3, x + 4));
    }
    loops.push_str("S\n");
    let c2 = b.stream("", loops.as_bytes());
    let p2 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1000 1000] /Contents {c2} 0 R >>"
    ));
    b.finish(&[p0, p1, p2])
}

fn build_fonts() -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let entries: [(&str, &str, bool, bool, &str); 6] = [
        ("Arial", "Arial", false, false, "Hello 123"),
        ("Arial-BoldMT", "Arial-BoldMT", true, false, "Bold 456"),
        ("TimesNewRomanPS-ItalicMT", "TimesNewRomanPS-ItalicMT", false, true, "Italic 789"),
        ("Liberation#20Sans", "Liberation Sans", false, false, "Lib 321"),
        ("NoSuchFontFamilyXYZ", "NoSuchFontFamilyXYZ", false, false, "Missing 654"),
        ("KozMinPro-Regular", "KozMinPro-Regular", false, false, "日本語"),
    ];
    let mut pages = Vec::new();
    for (pdf_name, font_name, bold, italic, text) in entries {
        let content = if font_name == "KozMinPro-Regular" {
            String::from("BT /F1 24 Tf 12 18 Td <304230423044> Tj ET")
        } else {
            format!("BT /F1 24 Tf 10 12 Td ({text}) Tj ET")
        };
        let stream_obj = b.stream("", content.as_bytes());
        let font_obj = if font_name == "KozMinPro-Regular" {
            let desc = b.add_str(format!(
                "<< /Type /FontDescriptor /FontName /{pdf_name} /Flags 4 /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>"
            ));
            let cid = b.add_str(format!(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{pdf_name} /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 6 >> /DW 1000 /FontDescriptor {desc} 0 R >>"
            ));
            b.add_str(format!(
                "<< /Type /Font /Subtype /Type0 /BaseFont /{pdf_name} /Encoding /UniJIS-UCS2-H /DescendantFonts [{cid} 0 R] >>"
            ))
        } else {
            let widths = vec!["500"; 95].join(" ");
            let flags = if italic { 96 } else { 32 };
            let angle = if italic { -12 } else { 0 };
            let weight = if bold { " /FontWeight 700" } else { "" };
            let desc = b.add_str(format!(
                "<< /Type /FontDescriptor /FontName /{pdf_name} /Flags {flags} /FontBBox [0 -200 1000 900] /ItalicAngle {angle} /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80{weight} >>"
            ));
            b.add_str(format!(
                "<< /Type /Font /Subtype /TrueType /BaseFont /{pdf_name} /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 126 /Widths [{widths}] /FontDescriptor {desc} 0 R >>"
            ))
        };
        let page = b.add_str(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 160 50] /Resources << /Font << /F1 {font_obj} 0 R >> >> /Contents {stream_obj} 0 R >>"
        ));
        pages.push(page);
    }
    b.finish(&pages)
}

fn fields(out: &mut Vec<u8>, values: &[u32], widths: &[usize]) {
    for (v, w) in values.iter().zip(widths) {
        out.extend_from_slice(&v.to_be_bytes()[4 - w..]);
    }
}

fn truetype_empty(glyphs: u16) -> Vec<u8> {
    let n = u32::from(glyphs);
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    fields(
        &mut head,
        &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0],
        &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2],
    );
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    fields(
        &mut hhea,
        &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, n],
        &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2],
    );
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    fields(&mut maxp, &[0x10000, n], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..n).flat_map(|_| [0x03, 0xE8, 0, 0]).collect()));
    tables.push((b"loca", vec![0; (n as usize + 1) * 2]));
    tables.push((b"glyf", Vec::new()));
    tables.sort_by_key(|t| *t.0);
    let mut out = Vec::new();
    fields(&mut out, &[0x10000, tables.len() as u32, 0, 0, 0], &[4, 2, 2, 2, 2]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        fields(&mut out, &[0, offset as u32, data.len() as u32], &[4, 4, 4]);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn build_cjk() -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let font = truetype_empty(848);
    let font_file = b.stream(&format!("/Length1 {}", font.len()), &font);
    let desc = b.add_str(format!(
        "<< /Type /FontDescriptor /FontName /KXRNCQ+AokinMincho /Flags 4 /FontBBox [0 -120 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 80 /FontFile2 {font_file} 0 R >>"
    ));
    let cid = b.add_str(format!(
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /KXRNCQ+AokinMincho /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 1 >> /DW 1000 /FontDescriptor {desc} 0 R >>"
    ));
    let type0 = b.add_str(format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /KXRNCQ+AokinMincho /Encoding /Identity-V /DescendantFonts [{cid} 0 R] >>"
    ));
    let c0 = b.stream("", b"BT /F1 24 Tf 100 180 Td <034b034d034f> Tj ET");
    let c1 = b.stream("", b"BT /F1 24 Tf 20 100 Td <034b034b034d> Tj ET");
    let p0 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 {type0} 0 R >> >> /Contents {c0} 0 R >>"
    ));
    let p1 = b.add_str(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 {type0} 0 R >> >> /Contents {c1} 0 R >>"
    ));
    b.finish(&[p0, p1])
}

// ---- Cases and scales -------------------------------------------------------------------------

const TILED_CASES: &[(DocKind, u8, f64)] = &[
    (DocKind::Multi, 0, 1.0),
    (DocKind::Multi, 1, 1.0),
    (DocKind::Multi, 2, 1.0),
    (DocKind::Multi, 3, 1.0),
    (DocKind::Multi, 4, 1.0),
    (DocKind::Multi, 3, 0.37),
    (DocKind::Other, 0, 1.0),
    (DocKind::Other, 1, 1.0),
    (DocKind::Clip, 0, 1.0),
    (DocKind::Clip, 1, 1.0),
    (DocKind::Clip, 2, 1.0),
    (DocKind::Clip, 0, 0.5),
    (DocKind::Clip, 1, 1.33),
    (DocKind::Clip, 2, 0.37),
    (DocKind::Clip, 3, 1.0),
    (DocKind::Clip, 3, 0.37),
    (DocKind::Trans, 0, 1.0),
    (DocKind::Trans, 0, 0.5),
    (DocKind::Trans, 1, 1.0),
    (DocKind::Trans, 2, 1.0),
    (DocKind::Trans, 2, 0.72),
    (DocKind::Trans, 3, 1.0),
    (DocKind::Trans, 4, 1.0),
    (DocKind::Trans, 5, 1.0),
    (DocKind::Trans, 6, 1.0),
    (DocKind::Trans, 7, 1.0),
    (DocKind::Images, 0, 1.0),
    (DocKind::Images, 0, 0.5),
    (DocKind::Images, 0, 0.25),
    (DocKind::Images, 0, 0.125),
    (DocKind::Images, 1, 0.25),
    (DocKind::Images, 1, 0.5),
    (DocKind::Images, 2, 0.25),
    (DocKind::Images, 2, 0.5),
    (DocKind::Images, 6, 1.0),
    (DocKind::Images, 7, 0.25),
    (DocKind::Images, 8, 1.0),
    (DocKind::Precision, 0, 64.0 / 14400.0),
    (DocKind::Precision, 0, 128.0 / 14400.0),
    (DocKind::Precision, 0, 256.0 / 14400.0),
    (DocKind::Precision, 1, 1.0),
    (DocKind::Precision, 2, 0.064),
    (DocKind::Precision, 2, 0.128),
    (DocKind::Fonts, 0, 1.0),
    (DocKind::Fonts, 1, 1.0),
    (DocKind::Fonts, 2, 1.0),
    (DocKind::Fonts, 3, 1.0),
    (DocKind::Fonts, 4, 1.0),
    (DocKind::Fonts, 5, 1.0),
    (DocKind::Cjk, 0, 1.0),
    (DocKind::Cjk, 1, 1.0),
    (DocKind::Recovery, 0, 0.25),
    (DocKind::Recovery, 1, 1.0),
    (DocKind::Recovery, 2, 1.0),
    (DocKind::Recovery, 3, 1.0),
    (DocKind::Recovery, 4, 1.0),
    (DocKind::Recovery, 5, 1.0),
    (DocKind::Recovery, 6, 1.0),
];

const PARALLEL_CASES: &[(DocKind, u8, f64)] = &[
    (DocKind::Images, 3, 1.0),
    (DocKind::Images, 4, 0.95),
    (DocKind::Images, 4, 0.72),
    (DocKind::Images, 4, 0.99),
    (DocKind::Images, 5, 0.95),
    (DocKind::Images, 5, 0.72),
];

const ZOOM_CASES: &[(DocKind, u8, f64)] = &[
    (DocKind::Multi, 2, 4.0),
    (DocKind::Clip, 0, 4.0),
    (DocKind::Clip, 1, 4.0),
    (DocKind::Trans, 3, 4.0),
    (DocKind::Trans, 0, 1.33),
];

fn tiled_count() -> usize {
    TILED_CASES.len()
}
fn parallel_count() -> usize {
    PARALLEL_CASES.len()
}
fn render_case_count() -> usize {
    TILED_CASES.len() + PARALLEL_CASES.len() + ZOOM_CASES.len()
}
fn case_at(index: usize) -> (DocKind, usize, f64) {
    if index < TILED_CASES.len() {
        let (k, p, s) = TILED_CASES[index];
        return (k, usize::from(p), s);
    }
    let index = index - TILED_CASES.len();
    if index < PARALLEL_CASES.len() {
        let (k, p, s) = PARALLEL_CASES[index];
        return (k, usize::from(p), s);
    }
    let (k, p, s) = ZOOM_CASES[index - PARALLEL_CASES.len()];
    (k, usize::from(p), s)
}

fn first_case_for_doc(kind: DocKind) -> Option<usize> {
    (0..render_case_count()).find(|&i| case_at(i).0 == kind)
}

fn case_for(kind: DocKind, page: usize, scale: f64) -> Option<usize> {
    (0..render_case_count()).find(|&i| {
        let (k, p, s) = case_at(i);
        k == kind && p == page && s.to_bits() == scale.to_bits()
    })
}

// ---- Cold references --------------------------------------------------------------------------

struct RefData {
    width: u32,
    height: u32,
    data: Vec<u8>,
    truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RefKey {
    kind: DocKind,
    page: u16,
    scale_bits: u64,
    night: bool,
}

struct RefReq {
    page: usize,
    scale: f64,
    night: bool,
    bytes: Arc<Vec<u8>>,
    reply: mpsc::Sender<Result<RefData, String>>,
}

fn ref_sender() -> &'static mpsc::Sender<RefReq> {
    static TX: OnceLock<mpsc::Sender<RefReq>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<RefReq>();
        std::thread::Builder::new()
            .name("render-invariants-ref".into())
            .spawn(move || {
                while let Ok(req) = rx.recv() {
                    let result = (|| {
                        let doc = Document::from_bytes((*req.bytes).clone(), None).map_err(|e| e.to_string())?;
                        let mut r = RenderRequest::page_f64(req.page, req.scale).threads(1);
                        r.theme = if req.night { PageTheme::Night } else { PageTheme::Original };
                        let b = doc.render(&r, &CancelToken::new()).map_err(|e| e.to_string())?;
                        Ok(RefData { width: b.width, height: b.height, data: b.data, truncated: b.truncated })
                    })();
                    let _ = req.reply.send(result);
                }
            })
            .expect("spawn reference thread");
        tx
    })
}

type RefCache = HashMap<RefKey, Result<Arc<RefData>, String>>;

fn get_ref(kind: DocKind, page: usize, scale: f64, night: bool) -> Result<Arc<RefData>, Failure> {
    static MAP: OnceLock<Mutex<RefCache>> = OnceLock::new();
    let key = RefKey { kind, page: page as u16, scale_bits: scale.to_bits(), night };
    let map = MAP.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = map.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return entry.clone().map_err(|e| Failure::assert("cold-reference-render", e));
    }
    let bytes = bytes_for(kind, None);
    let (tx, rx) = mpsc::channel();
    ref_sender()
        .send(RefReq { page, scale, night, bytes, reply: tx })
        .map_err(|e| Failure::assert("cold-reference-send", e.to_string()))?;
    let result = rx.recv().map_err(|e| Failure::assert("cold-reference-recv", e.to_string()))?;
    let stored = result.map(Arc::new);
    map.lock().unwrap_or_else(|e| e.into_inner()).insert(key, stored.clone());
    stored.map_err(|e| Failure::assert("cold-reference-render", e))
}

// ---- Font probes ------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ProbeSpec {
    Family(&'static str, bool, bool),
    Covering(char, [u8; 4], Option<&'static str>),
}

const PROBE_SPECS: &[ProbeSpec] = &[
    ProbeSpec::Family("Arial", false, false),
    ProbeSpec::Family("Arial-BoldMT", true, false),
    ProbeSpec::Family("TimesNewRomanPS-ItalicMT", false, true),
    ProbeSpec::Family("Liberation Sans", false, false),
    ProbeSpec::Family("NoSuchFontFamilyXYZ", false, false),
    ProbeSpec::Covering('あ', *b"Hani", Some("ja")),
];

type FontSig = (usize, u32, u64);

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn face_sig(face: Option<Face>) -> Option<FontSig> {
    static HASHES: OnceLock<Mutex<HashMap<(usize, usize), u64>>> = OnceLock::new();
    let (data, index) = face?;
    let inner: &dyn AsRef<[u8]> = &*data;
    let bytes: &[u8] = AsRef::<[u8]>::as_ref(inner);
    let key = (bytes.as_ptr() as usize, bytes.len());
    let hashes = HASHES.get_or_init(|| Mutex::new(HashMap::new()));
    let hash = if let Some(&h) = hashes.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        h
    } else {
        let h = fnv1a(bytes);
        hashes.lock().unwrap_or_else(|e| e.into_inner()).insert(key, h);
        h
    };
    Some((bytes.len(), index, hash))
}

fn raw_probe_face(spec: ProbeSpec) -> Option<Face> {
    match spec {
        ProbeSpec::Family(name, bold, italic) => fonts::family(name, bold, italic),
        ProbeSpec::Covering(c, script, lang) => fonts::covering(c, script, lang),
    }
}

fn font_baseline() -> &'static Vec<Option<FontSig>> {
    static BASE: OnceLock<Vec<Option<FontSig>>> = OnceLock::new();
    BASE.get_or_init(|| PROBE_SPECS.iter().map(|&spec| face_sig(raw_probe_face(spec))).collect())
}

// ---- Host and trial ---------------------------------------------------------------------------

struct OpenDoc {
    kind: DocKind,
    doc: Document,
}

struct Trial {
    docs: Vec<OpenDoc>,
    plant: Option<String>,
    warm: bool,
}

impl Host for Suite {
    type App = Trial;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Trial, Failure> {
        let _ = font_baseline();
        let plant = match ctx.bug.as_deref() {
            Some(b) if b == DEFAULT_BUG || NAMED_BUGS.contains(&b) => Some(b.to_string()),
            _ => None,
        };
        let mut docs = Vec::new();
        for kind in DOCS {
            let bytes = bytes_for(kind, plant.as_deref());
            let doc = Document::from_bytes((*bytes).clone(), None).map_err(|e| Failure::assert("open-document", format!("{kind:?}: {e}")))?;
            docs.push(OpenDoc { kind, doc });
        }
        Ok(Trial { docs, plant, warm: false })
    }

    fn act(&self, trial: &mut Trial, action: Action, _: &HostCtx) -> Result<(), Failure> {
        trial.act(action)
    }
}

impl Trial {
    fn act(&mut self, action: Action) -> Result<(), Failure> {
        match action {
            Action::Render { case, night, threads, direct } => {
                if case >= render_case_count() {
                    return Err(Failure::assert("render-case", format!("case {case} out of range")));
                }
                let companion = case < tiled_count() && threads <= 1;
                self.render_checked(case, night, threads, direct, companion)
            }
            Action::Tiled { case, night, threads } => {
                if case >= tiled_count() {
                    return Err(Failure::assert("tiled-case", format!("case {case} out of range")));
                }
                self.tiled_checked(case, night, threads)
            }
            Action::ZoomRegion { variant, threads, direct, tight_budget } => {
                self.zoom_region_checked(variant, threads, direct, tight_budget)
            }
            Action::Cancel { case, night, mode } => {
                if case >= render_case_count() {
                    return Err(Failure::assert("cancel-case", format!("case {case} out of range")));
                }
                self.cancel_checked(case, night, mode)
            }
            Action::Trim { all } => {
                reader_core::trim_caches(all);
                Ok(())
            }
            Action::Reopen { doc } => {
                if doc >= self.docs.len() {
                    return Err(Failure::assert("reopen-doc", format!("doc {doc} out of range")));
                }
                self.reopen_checked(doc)
            }
            Action::TextRender { doc, page, text_first, trim } => self.text_render_checked(doc, page, text_first, trim),
            Action::FontProbe { query } => {
                if query >= PROBE_SPECS.len() {
                    return Err(Failure::assert("font-probe", format!("query {query} out of range")));
                }
                self.check_probe(query)
            }
            Action::FractionalRegionEdge { case } => {
                if case >= 2 {
                    return Err(Failure::assert("fractional-region-case", format!("case {case} out of range")));
                }
                self.fractional_region_edge_checked(case)
            }
            Action::WarmFonts => self.warm_fonts(),
        }
    }

    fn make_request(&self, page: usize, scale: f64, night: bool, threads: usize, direct: bool) -> RenderRequest {
        let mut req = if self.plant.as_deref() == Some("f32-scale-truncation") {
            // A request whose exact scale lost precision through f32, as before the f64 sizing path.
            RenderRequest::page_f64(page, f64::from(scale as f32))
        } else {
            RenderRequest::page_f64(page, scale)
        };
        req.theme = if night { PageTheme::Night } else { PageTheme::Original };
        req.threads = threads as u16;
        req.display_list = !direct;
        req
    }

    fn mutate_returned(&self, threads: usize, bm: &mut Bitmap) {
        if self.plant.as_deref() == Some("thread-nondeterminism") && threads > 1 && !bm.data.is_empty() {
            let w = bm.width as usize;
            let h = bm.height as usize;
            let row = (h / 2).min(h - 1);
            let col = (w / 2).min(w - 1);
            let at = (row * w + col) * 4;
            bm.data[at] ^= 1;
        }
    }

    fn render_raw(&self, kind: DocKind, req: &RenderRequest) -> Result<Bitmap, Failure> {
        let doc = &self.docs[kind as usize].doc;
        doc.render(req, &CancelToken::new()).map_err(|e| {
            Failure::assert("render-call", format!("{kind:?} page {} scale {}: {e}", req.page, req.scale_f64()))
        })
    }

    fn render_checked(&self, case: usize, night: bool, threads: usize, direct: bool, companion: bool) -> Result<(), Failure> {
        let (kind, page, scale) = case_at(case);
        let req = self.make_request(page, scale, night, threads, direct);
        let mut bm = self.render_raw(kind, &req)?;
        self.mutate_returned(threads, &mut bm);
        let label = format!("{kind:?} p{page} scale={scale} night={night} threads={threads} direct={direct}");
        self.verify_bitmap(kind, page, scale, night, &bm, &label)?;
        if companion {
            let req2 = self.make_request(page, scale, night, 4, direct);
            let bm2 = self.render_raw(kind, &req2)?;
            self.verify_bitmap(kind, page, scale, night, &bm2, &format!("{label} companion-4T"))?;
            if bm2.data != bm.data {
                return Err(Failure::assert("threads-render-matches-reference", format!("{label}: 1T and 4T renders differ")));
            }
        }
        Ok(())
    }

    fn tiled_checked(&self, case: usize, night: bool, threads: usize) -> Result<(), Failure> {
        let (kind, page, scale) = case_at(case);
        let label = format!("{kind:?} p{page} scale={scale} night={night} tiled");
        let whole_req = self.make_request(page, scale, night, threads, true);
        let mut whole = self.render_raw(kind, &whole_req)?;
        self.mutate_returned(threads, &mut whole);
        self.verify_bitmap(kind, page, scale, night, &whole, &format!("{label} direct"))?;
        let req = self.make_request(page, scale, night, threads, false);
        let (fw, fh) = {
            let r = get_ref(kind, page, scale, night)?;
            (r.width, r.height)
        };
        let mut assembled = vec![0u8; fw as usize * fh as usize * 4];
        let tile = 96u32;
        let mut ty = 0;
        while ty < fh {
            let th = tile.min(fh - ty);
            let mut tx = 0;
            while tx < fw {
                let tw = tile.min(fw - tx);
                let tile_req = req.clone().region(PixelRect { x: tx, y: ty, w: tw, h: th });
                let mut tb = self.render_raw(kind, &tile_req)?;
                self.mutate_returned(threads, &mut tb);
                if tb.width != tw || tb.height != th {
                    return Err(Failure::assert("tiled-tile-size", format!("{label} tile ({tx},{ty},{tw},{th}) got {}x{}", tb.width, tb.height)));
                }
                for row in 0..th {
                    let src = (row * tw * 4) as usize;
                    let dst = (((ty + row) * fw + tx) * 4) as usize;
                    assembled[dst..dst + (tw * 4) as usize].copy_from_slice(&tb.data[src..src + (tw * 4) as usize]);
                }
                tx += tile;
            }
            ty += tile;
        }
        let reference = get_ref(kind, page, scale, night)?;
        if assembled != reference.data {
            let at = assembled
                .chunks(4)
                .zip(reference.data.chunks(4))
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let x = at % fw as usize;
            let y = at / fw as usize;
            return Err(Failure::assert(
                "tiled-replay-matches-reference",
                format!("{label}: first pixel difference at ({x}, {y}): got {:?}, want {:?}", &assembled[at * 4..at * 4 + 4], &reference.data[at * 4..at * 4 + 4]),
            ));
        }
        Ok(())
    }

    fn zoom_region_checked(&self, variant: usize, threads: usize, direct: bool, tight_budget: bool) -> Result<(), Failure> {
        struct RestoreBudget(Option<usize>);
        impl Drop for RestoreBudget {
            fn drop(&mut self) {
                if let Some(b) = self.0 {
                    reader_core::set_display_list_budget(b);
                }
            }
        }
        const TIGHT: usize = 64 * 1024;
        let _restore = if tight_budget {
            reader_core::set_display_list_budget(TIGHT);
            RestoreBudget(Some(320 << 20))
        } else {
            RestoreBudget(None)
        };
        let (page, scale, rect) = match variant % 10 {
            // Tiled odd-dimension JPX: center tile boundary + 1-px stripes at 1x, 0.5x, 4x, and odd edge tile.
            0 => (7usize, 1.0, PixelRect::new(480, 480, 64, 64)),
            1 => (7, 0.5, PixelRect::new(208, 208, 96, 96)),
            2 => (7, 4.0, PixelRect::new(496 * 4, 496 * 4, 64, 64)),
            3 => (7, 1.0, PixelRect::new(961, 963, 64, 64)),
            // Long polyline + normal/inverted-BBox Form XObjects (direct tile culling vs full page).
            4 => (8, 1.0, PixelRect::new(64, 64, 96, 96)),
            5 => (8, 2.0, PixelRect::new(160, 160, 128, 128)),
            // 1024x1024 FlateDecode RGB + /SMask scanline window.
            6 => (9, 1.0, PixelRect::new(180, 180, 96, 96)),
            // /Rotate 90 reduced JPX (0.6x) and one-axis-reduced JPX (x reduced, y enlarged).
            7 => (10, 0.6, PixelRect::new(260, 260, 96, 96)),
            8 => (11, 1.0, PixelRect::new(250, 550, 96, 96)),
            // 1200-point 9 pt wide round-join polyline (exact stroke-expansion mode on trim).
            _ => (12, 1.0, PixelRect::new(160, 80, 120, 160)),
        };
        let req_rect = if page == 9 && self.plant.as_deref() == Some("flate-window-shifted") {
            PixelRect::new(rect.x + 1, rect.y, rect.w, rect.h)
        } else {
            rect
        };
        let req = self.make_request(page, scale, false, threads, direct).region(req_rect);
        let mut bm = self.render_raw(DocKind::Images, &req)?;
        self.mutate_returned(threads, &mut bm);
        let label = format!("Images p{page} v={variant} scale={scale} threads={threads} direct={direct} tight={tight_budget}");
        if bm.truncated {
            return Err(Failure::assert("zoom-region-complete", format!("{label}: unexpectedly truncated")));
        }
        if bm.width != rect.w || bm.height != rect.h {
            return Err(Failure::assert("zoom-region-size", format!("{label}: got {}x{}, want {}x{}", bm.width, bm.height, rect.w, rect.h)));
        }
        if tight_budget {
            let (held, _) = reader_core::display_list_usage();
            if held > TIGHT {
                return Err(Failure::assert("display-list-budget-respected", format!("{label}: held {held} > {TIGHT}")));
            }
        }
        if page == 7 && scale == 4.0 {
            // 1-px alternating blue/red stripes at source x=496..512, enlarged 4x.
            for col in 0..16u32 {
                let want = if col % 2 == 0 { [10, 20, 230] } else { [230, 20, 10] };
                let got = rgb_top(&bm.data, bm.width, bm.height, col * 4 + 2, 16)?;
                if got != want {
                    return Err(Failure::assert("jpx-zoom-stripe-sharp", format!("{label} col={col}: got {got:?}, want {want:?}")));
                }
            }
            return Ok(());
        }
        // Vector strokes flattened in f32 after shifting by the tile origin can cross a 0.5/255
        // rounding boundary by 1 LSB relative to the unshifted full page; check <= 1 LSB against
        // the full page and exact bit equality between direct (culled) and display-list (unculled)
        // tile renders when the budget allows recording. Raster pages stay strictly 0 LSB.
        let is_vector = matches!(page, 8 | 12);
        let tol = if is_vector { 1u8 } else { 0u8 };
        if is_vector && direct && !tight_budget {
            let dl_req = self.make_request(page, scale, false, threads, false).region(rect);
            let dl_bm = self.render_raw(DocKind::Images, &dl_req)?;
            if bm.data != dl_bm.data {
                let at = bm.data.chunks(4).zip(dl_bm.data.chunks(4)).position(|(a, b)| a != b).unwrap_or(0);
                return Err(Failure::assert(
                    "zoom-region-direct-matches-list",
                    format!("{label}: mismatch vs display-list tile at ({}, {}): got {:?}, want {:?}", at % rect.w as usize, at / rect.w as usize, &bm.data[at * 4..at * 4 + 4], &dl_bm.data[at * 4..at * 4 + 4]),
                ));
            }
        }
        let reference = get_ref(DocKind::Images, page, scale, false)?;
        for y in 0..rect.h {
            for x in 0..rect.w {
                let ri = (((rect.y + y) * reference.width + (rect.x + x)) * 4) as usize;
                let bi = ((y * rect.w + x) * 4) as usize;
                let got = &bm.data[bi..bi + 4];
                let want = &reference.data[ri..ri + 4];
                if got.iter().zip(want).any(|(a, b)| a.abs_diff(*b) > tol) {
                    return Err(Failure::assert(
                        "zoom-region-matches-reference",
                        format!("{label}: mismatch at ({}, {}): got {got:?}, want {want:?}", rect.x + x, rect.y + y),
                    ));
                }
            }
        }
        if page == 7 && scale == 1.0 && rect.x == 480 {
            let even = rgb_top(&bm.data, bm.width, bm.height, 20, 20)?;
            let odd = rgb_top(&bm.data, bm.width, bm.height, 21, 20)?;
            if even != [10, 20, 230] || odd != [230, 20, 10] {
                return Err(Failure::assert("jpx-window-stripe-exact", format!("{label}: even={even:?} odd={odd:?}")));
            }
        }
        Ok(())
    }

    fn cancel_checked(&self, case: usize, night: bool, mode: usize) -> Result<(), Failure> {
        let (kind, page, scale) = case_at(case);
        let req = self.make_request(page, scale, night, 2, false);
        let reference = get_ref(kind, page, scale, night)?;
        let doc = self.docs[kind as usize].doc.clone();
        let result = if mode == 0 {
            let token = CancelToken::new();
            token.cancel();
            doc.render(&req, &token)
        } else {
            let token = CancelToken::new();
            let worker_token = token.clone();
            let worker_doc = doc.clone();
            let handle = std::thread::Builder::new()
                .name("render-invariants-cancel".into())
                .spawn(move || worker_doc.render(&req, &worker_token))
                .map_err(|e| Failure::assert("cancel-spawn", e.to_string()))?;
            for _ in 0..128 {
                std::hint::spin_loop();
            }
            token.cancel();
            handle.join().map_err(|_| Failure::assert("cancel-join", "render worker panicked"))?
        };
        match result {
            Err(e) if e.kind == ErrorKind::Cancelled => {}
            Err(e) => {
                return Err(Failure::assert("cancel-result", format!("{kind:?} p{page} scale={scale} mode={mode}: unexpected error {e}")));
            }
            Ok(bm) => {
                if bm.width != reference.width || bm.height != reference.height || bm.data != reference.data {
                    return Err(Failure::assert("cancel-clean-bitmap", format!("{kind:?} p{page} scale={scale} mode={mode}: cancelled render returned a different bitmap")));
                }
            }
        }
        self.render_checked(case, night, 1, false, false)
    }

    fn reopen_checked(&mut self, slot: usize) -> Result<(), Failure> {
        let kind = DOCS[slot];
        let bytes = bytes_for(kind, self.plant.as_deref());
        let fresh = Document::from_bytes((*bytes).clone(), None).map_err(|e| Failure::assert("reopen-document", e.to_string()))?;
        self.docs[slot].doc = fresh;
        reader_core::trim_caches(false);
        let _ = self.docs[slot].kind;
        if let Some(case) = first_case_for_doc(kind) {
            self.render_checked(case, false, 1, false, false)?;
        }
        Ok(())
    }

    fn fractional_region_edge_checked(&self, case: usize) -> Result<(), Failure> {
        let (dpi, x, y, w, h, want_w, want_h) = match case {
            0 => (90.0f64, 40.5f64, 40.5f64, 200.5f64, 100.5f64, 252u32, 127u32),
            1 => (92.0, 40.5, 40.5, 200.0, 100.0, 257, 129),
            _ => return Err(Failure::assert("fractional-region-case", format!("case {case} out of range"))),
        };
        let mut b = PdfBuilder::new();
        let x1 = x + w;
        let y1 = y + h;
        // Top-down region edges map to bottom-up PDF y; border strips sit just inside the far edges.
        let content = format!(
            "1 0 0 rg\n{} {} 1 {h} re f\n{x} {} {w} 1 re f\n",
            x1 - 1.0,
            792.0 - y1,
            792.0 - y1
        );
        let c = b.stream("", content.as_bytes());
        let p = b.add_str(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {c} 0 R >>"
        ));
        let pdf = b.finish(&[p]);
        let scratch = ScratchDir::new("fractional-region")?;
        let pdf_path = scratch.path("page.pdf");
        let out_path = scratch.path("out.png");
        std::fs::write(&pdf_path, &pdf).map_err(|e| Failure::assert("fractional-region-write", format!("{}: {e}", pdf_path.display())))?;
        let scale = dpi / 72.0;
        let (req_w, req_h) = if self.plant.as_deref() == Some("fractional-region-far-edge-clipped") {
            // Pre-fix size: floor(x * scale) + ceil(w * scale), one pixel short at these edges.
            (w - 1.0 / scale, h - 1.0 / scale)
        } else {
            (w, h)
        };
        let region = format!("{x},{y},{req_w:.6},{req_h:.6}");
        let dpi_arg = format!("{dpi}");
        let bin = crate::agent_tools::cli_binary()?;
        let output = Command::new(&bin)
            .args(["render"])
            .arg(&pdf_path)
            .args(["-p", "1", "--dpi", dpi_arg.as_str(), "--region", region.as_str(), "--background", "transparent", "-o"])
            .arg(&out_path)
            .output()
            .map_err(|e| Failure::assert("fractional-region-cli", format!("{}: {e}", bin.display())))?;
        if !output.status.success() {
            return Err(Failure::assert(
                "fractional-region-cli",
                format!("case {case}: exit {:?}: {}", output.status.code(), String::from_utf8_lossy(&output.stderr).trim()),
            ));
        }
        let png = std::fs::read(&out_path).map_err(|e| Failure::assert("fractional-region-read", format!("{}: {e}", out_path.display())))?;
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().map_err(|e| Failure::assert("fractional-region-png", e.to_string()))?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| Failure::assert("fractional-region-png", "PNG too large"))?];
        let info = reader.next_frame(&mut buf).map_err(|e| Failure::assert("fractional-region-png", e.to_string()))?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err(Failure::assert("fractional-region-png", format!("case {case}: export PNG is {:?} {:?}", info.color_type, info.bit_depth)));
        }
        buf.truncate(info.buffer_size());
        let (width, height) = (info.width, info.height);
        if width != want_w || height != want_h {
            return Err(Failure::assert("fractional-region-edge-size", format!("case {case}: got {width}x{height}, want {want_w}x{want_h}")));
        }
        let right = rgb_top(&buf, width, height, width - 1, height / 2)?;
        if !(right[0] > 180 && right[1] < 80 && right[2] < 80) {
            return Err(Failure::assert("fractional-region-far-edge-red", format!("case {case}: far-right pixel {right:?}")));
        }
        let bottom = rgb_top(&buf, width, height, width / 2, height - 1)?;
        if !(bottom[0] > 180 && bottom[1] < 80 && bottom[2] < 80) {
            return Err(Failure::assert("fractional-region-far-edge-red", format!("case {case}: far-bottom pixel {bottom:?}")));
        }
        Ok(())
    }

    fn text_render_checked(&mut self, doc_slot: usize, page: usize, text_first: bool, trim: usize) -> Result<(), Failure> {
        if doc_slot != DocKind::Cjk as usize || page > 1 {
            return Err(Failure::assert("text-render-args", format!("doc {doc_slot} page {page}")));
        }
        let expected = if page == 0 { "あいう" } else { "ああい" };
        let trim_caches = || match trim {
            0 => {}
            1 => reader_core::trim_caches(false),
            _ => reader_core::trim_caches(true),
        };
        let text_page = &self.docs[doc_slot].doc;
        let check_text = || -> Result<(), Failure> {
            let tp = text_page.text_page(page).map_err(|e| Failure::assert("text-page", e.to_string()))?;
            let got: String = tp.text().chars().filter(|c| !c.is_whitespace()).collect();
            if got != expected {
                return Err(Failure::assert("text-extraction", format!("page {page}: got {got:?}, want {expected:?}")));
            }
            Ok(())
        };
        let render_cjk = || -> Result<(), Failure> {
            let case = case_for(DocKind::Cjk, page, 1.0).ok_or_else(|| Failure::assert("cjk-case", "missing CJK render case"))?;
            self.render_checked(case, false, 1, false, false)
        };
        if text_first {
            check_text()?;
            trim_caches();
            render_cjk()?;
        } else {
            render_cjk()?;
            trim_caches();
            check_text()?;
        }
        Ok(())
    }

    fn probe_sig(&self, query: usize) -> Option<FontSig> {
        let spec = PROBE_SPECS[query];
        let base_face = raw_probe_face(spec);
        let base = face_sig(base_face.clone());
        if self.plant.as_deref() == Some("font-fallback-drift") && self.warm {
            let alt_sig = match spec {
                ProbeSpec::Family(name, bold, italic) => face_sig(fonts::family(name, !bold, italic)),
                ProbeSpec::Covering(_, script, lang) => face_sig(fonts::covering('日', script, lang)),
            };
            if let Some(a) = alt_sig
                && Some(a) != base
            {
                return Some(a);
            }
            return base.map(|(len, index, hash)| (len, index.wrapping_add(1), hash ^ 0x9e37_79b9_7f4a_7c15));
        }
        base
    }

    fn check_probe(&self, query: usize) -> Result<(), Failure> {
        let want = font_baseline()[query];
        let got = self.probe_sig(query);
        if got != want {
            return Err(Failure::assert("font-probe-matches-cold-baseline", format!("query {query} ({:?}): got {got:?}, want {want:?}", query)));
        }
        Ok(())
    }

    fn warm_fonts(&mut self) -> Result<(), Failure> {
        let _ = fonts::canonical_family("NoSuchFontFamilyXYZ");
        let _ = fonts::canonical_family("Arial");
        let _ = fonts::covering('あ', *b"Hani", Some("ja"));
        let _ = fonts::covering('字', *b"Hani", Some("zh"));
        self.warm = true;
        for q in 0..PROBE_SPECS.len() {
            self.check_probe(q)?;
        }
        for p in 0..6 {
            let case = case_for(DocKind::Fonts, p, 1.0).ok_or_else(|| Failure::assert("fonts-case", "missing font render case"))?;
            self.render_checked(case, false, 1, false, false)?;
        }
        Ok(())
    }

    fn verify_bitmap(&self, kind: DocKind, page: usize, scale: f64, night: bool, bm: &Bitmap, label: &str) -> Result<(), Failure> {
        let reference = get_ref(kind, page, scale, night)?;
        if bm.width != reference.width || bm.height != reference.height {
            return Err(Failure::assert(
                "render-size-matches-cold-reference",
                format!("{label}: got {}x{}, want {}x{}", bm.width, bm.height, reference.width, reference.height),
            ));
        }
        if bm.data != reference.data {
            let at = bm
                .data
                .chunks(4)
                .zip(reference.data.chunks(4))
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let x = at % reference.width as usize;
            let y = at / reference.width as usize;
            return Err(Failure::assert(
                "render-matches-cold-reference",
                format!(
                    "{label}: first pixel difference at ({x}, {y}): got {:?}, want {:?}",
                    &bm.data[at * 4..at * 4 + 4],
                    &reference.data[at * 4..at * 4 + 4]
                ),
            ));
        }
        if bm.truncated != reference.truncated {
            return Err(Failure::assert("render-truncation-matches-cold-reference", format!("{label}: truncated={} want={}", bm.truncated, reference.truncated)));
        }
        self.check_analytical(kind, page, scale, night, bm, label)
    }

    fn check_analytical(&self, kind: DocKind, page: usize, scale: f64, night: bool, bm: &Bitmap, label: &str) -> Result<(), Failure> {
        match (kind, page) {
            (DocKind::Images, 0) if !night && scale < 1.0 => {
                let full = get_ref(DocKind::Images, 0, 1.0, false)?;
                let denom = (1.0 / scale).round() as usize;
                if !matches!(denom, 2 | 4 | 8) {
                    return Ok(());
                }
                let sw = bm.width as usize;
                let sh = bm.height as usize;
                let want_w = 256 / denom;
                let want_h = 256 / denom;
                if sw != want_w || sh != want_h {
                    return Err(Failure::assert("jpeg-downscale-size", format!("{label}: got {sw}x{sh}, want {want_w}x{want_h}")));
                }
                let mut err = 0u64;
                for y in 0..sh {
                    for x in 0..sw {
                        let mut sum = [0u32; 3];
                        for dy in 0..denom {
                            for dx in 0..denom {
                                let fx = x * denom + dx;
                                let fy = y * denom + dy;
                                let i = (fy * full.width as usize + fx) * 4;
                                for (c, total) in sum.iter_mut().enumerate() {
                                    *total += u32::from(full.data[i + c]);
                                }
                            }
                        }
                        let si = (y * sw + x) * 4;
                        let area = (denom * denom) as u32;
                        for (c, total) in sum.iter().enumerate() {
                            err += u64::from(bm.data[si + c].abs_diff((total / area) as u8));
                        }
                    }
                }
                let mae = err as f64 / (sw * sh * 3) as f64;
                if mae >= 4.0 {
                    return Err(Failure::assert("jpeg-downscale-mae", format!("{label}: MAE {mae:.2} >= 4.0")));
                }
            }
            (DocKind::Images, 1) if !night && (scale == 0.25 || scale == 0.5) => {
                let w = bm.width;
                let h = bm.height;
                let want = [255u8, 127, 127];
                for (fx, fy) in [(1.0 / 4.0, 1.0 / 4.0), (3.0 / 4.0, 1.0 / 4.0), (1.0 / 4.0, 3.0 / 4.0), (3.0 / 4.0, 3.0 / 4.0)] {
                    let x = ((w as f64 * fx) as u32).min(w - 1);
                    let y = ((h as f64 * fy) as u32).min(h - 1);
                    let got = rgb_top(&bm.data, w, h, x, y)?;
                    if !near(got, want, 15) || got[0] <= 235 {
                        return Err(Failure::assert("matte-unpremultiply", format!("{label} at ({x},{y}): got {got:?}, want {want:?}")));
                    }
                }
            }
            (DocKind::Images, 2) if !night && (scale == 0.25 || scale == 0.5) => {
                let w = bm.width as usize;
                let h = bm.height as usize;
                // Average the interior: equal red (opaque) and white (keyed to
                // blue backdrop) 2 px stripes must average to ~[127, 0, 127].
                // If scaled IDCT ran before colour-keying, white stripes blend
                // to pink and stay opaque (~[254, 80, 79]).
                let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
                for y in 2..h.saturating_sub(2) {
                    for x in 2..w.saturating_sub(2) {
                        let i = (y * w + x) * 4;
                        sr += u64::from(bm.data[i]);
                        sg += u64::from(bm.data[i + 1]);
                        sb += u64::from(bm.data[i + 2]);
                        n += 1;
                    }
                }
                if n > 0 {
                    let mean = [(sr / n) as u8, (sg / n) as u8, (sb / n) as u8];
                    if !near(mean, [127, 0, 127], 35) {
                        return Err(Failure::assert("color-key-mask", format!("{label}: mean {mean:?}")));
                    }
                }
            }
            (DocKind::Images, 6) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                for (x, y, tag) in [
                    (1u32, 120u32, "axial-cmyk-start"),
                    (1, 40, "axial-sep-start"),
                ] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(got[0] > 225 && got[1] > 225 && got[2] > 225) {
                        return Err(Failure::assert("shading-gradient-endpoint", format!("{label} {tag}: got {got:?}, want near white")));
                    }
                }
                for (x, y, tag) in [
                    (78u32, 120u32, "axial-cmyk-end"),
                    (78, 40, "axial-sep-end"),
                ] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(got[0] < 40 && got[1] > 130 && got[2] > 170) {
                        return Err(Failure::assert("shading-gradient-endpoint", format!("{label} {tag}: got {got:?}, want cyan-ish")));
                    }
                }
                for (x, y, tag) in [(40u32, 120u32, "axial-cmyk-mid"), (40, 40, "axial-sep-mid")] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(90..=175).contains(&got[0]) || got[1] < 130 || got[2] < 170 {
                        return Err(Failure::assert("shading-gradient-midpoint", format!("{label} {tag}: got {got:?}")));
                    }
                }
                for (x, y, tag) in [(120u32, 120u32, "radial-cmyk-center"), (120, 40, "radial-sep-center")] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(got[0] > 220 && got[1] > 220 && got[2] > 220) {
                        return Err(Failure::assert("shading-gradient-center", format!("{label} {tag}: got {got:?}")));
                    }
                }
                for (x, y, tag) in [(137u32, 120u32, "radial-cmyk-mid"), (137, 40, "radial-sep-mid")] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(90..=175).contains(&got[0]) || got[1] < 130 || got[2] < 170 {
                        return Err(Failure::assert("shading-gradient-midpoint", format!("{label} {tag}: got {got:?}")));
                    }
                }
                for (x, y, tag) in [(157u32, 120u32, "radial-cmyk-end"), (157, 40, "radial-sep-end")] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !(got[0] < 40 && got[1] > 130 && got[2] > 170) {
                        return Err(Failure::assert("shading-gradient-endpoint", format!("{label} {tag}: got {got:?}, want cyan-ish")));
                    }
                }
                for (ys, x0, x1, tag) in [(120u32, 5u32, 75u32, "axial-cmyk-ramp"), (40, 5, 75, "axial-sep-ramp")] {
                    let mut prev = 255u8;
                    for x in (x0..=x1).step_by(5) {
                        let got = rgb_pdf(&bm.data, w, h, x, ys)?;
                        if got[0] > prev.saturating_add(1) {
                            return Err(Failure::assert("shading-gradient-monotonic", format!("{label} {tag}: {got:?} after red {prev} at x={x}")));
                        }
                        prev = got[0];
                    }
                }
                for (ys, tag) in [(120u32, "radial-cmyk-ramp"), (40, "radial-sep-ramp")] {
                    let mut prev = 255u8;
                    for x in (121..=156).step_by(5) {
                        let got = rgb_pdf(&bm.data, w, h, x, ys)?;
                        if got[0] > prev.saturating_add(1) {
                            return Err(Failure::assert("shading-gradient-monotonic", format!("{label} {tag}: {got:?} after red {prev} at x={x}")));
                        }
                        prev = got[0];
                    }
                }
            }
            (DocKind::Clip, 0) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                let checks: [(u32, u32, [u8; 3], u8, &str); 7] = [
                    (15, 50, [0, 255, 0], 6, "ring-green"),
                    (50, 38, [255, 255, 255], 3, "even-odd-hole"),
                    (5, 50, [255, 255, 255], 3, "outside-rect"),
                    (50, 5, [255, 255, 255], 3, "below-rect"),
                    (5, 5, [0, 0, 255], 4, "restored-clip-marker"),
                    (20, 78, [128, 128, 0], 8, "form-alpha-over-green"),
                    (80, 50, [0, 0, 255], 8, "nested-shading"),
                ];
                for (x, y, want, tol, tag) in checks {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !near(got, want, tol) {
                        return Err(Failure::assert("clip-stack-pixels", format!("{label} {tag} at ({x},{y}): got {got:?}, want {want:?}")));
                    }
                }
            }
            (DocKind::Clip, 1) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                for (x, y, want, tag) in [
                    (25u32, 75u32, [255u8, 0, 0], "round-h"),
                    (50, 25, [255, 0, 0], "round-l"),
                    (28, 78, [255, 0, 0], "round-disc-inside"),
                    (32, 82, [255, 255, 255], "round-disc-outside"),
                    (25, 25, [255, 255, 255], "butt-l"),
                    (75, 25, [255, 255, 255], "square-l"),
                    (75, 75, [255, 255, 255], "butt-h"),
                    (50, 75, [255, 255, 255], "square-h"),
                ] {
                    let got = rgb_pdf(&bm.data, w, h, x, y)?;
                    if !near(got, want, 4) {
                        return Err(Failure::assert("zero-length-stroke-caps", format!("{label} {tag} at ({x},{y}): got {got:?}, want {want:?}")));
                    }
                }
            }
            (DocKind::Trans, 0) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                let got = rgb_pdf(&bm.data, w, h, 60, 40)?;
                if !(120..=136).contains(&got[0]) || got[1] < 240 || got[2] > 10 {
                    return Err(Failure::assert("non-isolated-group-blend", format!("{label}: got {got:?}, want ~[128,255,0]")));
                }
            }
            (DocKind::Trans, 1) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                let left = rgb_pdf(&bm.data, w, h, 25, 20)?;
                let right = rgb_pdf(&bm.data, w, h, 75, 20)?;
                if !near(left, [191, 153, 128], 6) || !near(right, [159, 102, 64], 6) {
                    return Err(Failure::assert("non-isolated-smask-blend", format!("{label}: left {left:?} right {right:?}")));
                }
            }
            (DocKind::Trans, 2) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                let a = rgb_pdf(&bm.data, w, h, 15, 10)?;
                let b_px = rgb_pdf(&bm.data, w, h, 45, 10)?;
                let c = rgb_pdf(&bm.data, w, h, 75, 10)?;
                if !near(a, [128, 128, 64], 6) {
                    return Err(Failure::assert("blend-fallback-multiply", format!("{label} unknown->Multiply: got {a:?}")));
                }
                if !near(b_px, [128, 255, 128], 6) {
                    return Err(Failure::assert("blend-fallback-compatible", format!("{label} unknown->Compatible->Multiply: got {b_px:?}")));
                }
                if !near(b_px, c, 3) || near(a, b_px, 8) {
                    return Err(Failure::assert("blend-fallback-compatible-equals-normal", format!("{label}: compatible {b_px:?}, normal {c:?}, multiply {a:?}")));
                }
            }
            (DocKind::Trans, 3) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                for i in 0..9 {
                    let t = 0.12 + 0.76 * i as f64 / 8.0;
                    let x = 3.0 * (1.0 - t) * (1.0 - t) * t * 0.25 + 3.0 * (1.0 - t) * t * t * 0.75 + t * t * t;
                    let y = 3.0 * t * (1.0 - t);
                    let px = (x * 100.0).round() as i64;
                    let py = (y * 100.0).round() as i64;
                    let inside_y = (py - 4).max(0) as u32;
                    let outside_y = (py + 4).min(h as i64 - 1) as u32;
                    let inside = rgb_pdf(&bm.data, w, h, px as u32, inside_y)?;
                    let outside = rgb_pdf(&bm.data, w, h, px as u32, outside_y)?;
                    if !(inside[0] > 190 && inside[2] < 70) || !(outside[2] > 190 && outside[0] < 70) {
                        return Err(Failure::assert(
                            "curved-tile-smooth-edge",
                            format!("{label} t={t:.2} at x={px}: inside {inside:?}, outside {outside:?}"),
                        ));
                    }
                }
                let center = rgb_pdf(&bm.data, w, h, 50, 25)?;
                let above = rgb_pdf(&bm.data, w, h, 50, 90)?;
                if !(center[0] > 190 && center[2] < 70) || !(above[2] > 190 && above[0] < 70) {
                    return Err(Failure::assert("curved-tile-interior", format!("{label}: center {center:?} above {above:?}")));
                }
            }
            (DocKind::Trans, 4) if !night && scale == 1.0 => {
                let w = bm.width;
                let h = bm.height;
                let center = rgb_pdf(&bm.data, w, h, 50, 40)?;
                if !near(center, [0, 255, 0], 8) {
                    return Err(Failure::assert("layered-tile-inner-triangle", format!("{label}: got {center:?}")));
                }
            }
            (DocKind::Precision, 0) => {
                let target = (scale * 14400.0).round() as u32;
                if bm.width != target || bm.height != target {
                    return Err(Failure::assert("page-f64-exact-size", format!("{label}: got {}x{}, want {target}x{target}", bm.width, bm.height)));
                }
            }
            (DocKind::Trans, 6) if !night && scale == 1.0 => {
                let (w, h) = (bm.width, bm.height);
                for (x, want, name) in [(10, 178u8, "red"), (30, 105, "green"), (50, 227, "blue"), (70, 105, "bc-green")] {
                    let got = rgb_pdf(&bm.data, w, h, x, 10)?;
                    if !near(got, [want; 3], 2) {
                        return Err(Failure::assert("rgb-luminosity-mask-weights", format!("{label} {name}: got {got:?}, want ~{want}")));
                    }
                }
            }
            (DocKind::Trans, 7) if !night && scale == 1.0 => {
                let (w, h) = (bm.width, bm.height);
                let mul = rgb_pdf(&bm.data, w, h, 10, 10)?;
                let dif = rgb_pdf(&bm.data, w, h, 30, 10)?;
                if mul != [41, 41, 41] || dif != [110, 110, 110] {
                    return Err(Failure::assert("separable-blend-single-rounding", format!("{label}: mul={mul:?} dif={dif:?}")));
                }
            }
            (DocKind::Precision, 1) if !night && scale == 1.0 => {
                for (i, px) in bm.data.chunks(4).enumerate() {
                    if px[0] < 250 || px[1] < 250 || px[2] < 250 {
                        return Err(Failure::assert("type4-shading-f64-precision", format!("{label} pixel {i}: {px:?}")));
                    }
                }
            }
            (DocKind::Precision, 2) if !night => {
                let sum: u64 = bm.data.as_chunks::<4>().0.iter().map(|p| u64::from(255 - p[0])).sum();
                let ink = sum as f64 / (f64::from(bm.width) * f64::from(bm.height));
                let expected = 0.308;
                if (ink - expected).abs() >= expected * 0.15 {
                    return Err(Failure::assert("subpixel-curved-stroke-coverage", format!("{label}: ink={ink:.4}, want ~{expected:.3}")));
                }
            }
            (DocKind::Recovery, 0) if scale == 0.25 => {
                if (bm.width, bm.height) != (153, 198) {
                    return Err(Failure::assert("empty-mediabox-letter-size", format!("{label}: got {}x{}, want 153x198", bm.width, bm.height)));
                }
                if !night {
                    let got = rgb_pdf(&bm.data, bm.width, bm.height, 50, 50)?;
                    if !near(got, [255, 0, 0], 4) {
                        return Err(Failure::assert("empty-mediabox-renders", format!("{label}: got {got:?}")));
                    }
                }
            }
            (DocKind::Recovery, 1) if scale == 1.0 => {
                if (bm.width, bm.height) != (80, 60) {
                    return Err(Failure::assert("empty-cropbox-mediabox-size", format!("{label}: got {}x{}, want 80x60", bm.width, bm.height)));
                }
                if !night {
                    let got = rgb_pdf(&bm.data, bm.width, bm.height, 40, 30)?;
                    if !near(got, [0, 255, 0], 4) {
                        return Err(Failure::assert("empty-cropbox-renders", format!("{label}: got {got:?}")));
                    }
                }
            }
            (DocKind::Recovery, 2) if scale == 1.0 => {
                if (bm.width, bm.height) != (60, 80) {
                    return Err(Failure::assert("disjoint-cropbox-mediabox-size", format!("{label}: got {}x{}, want 60x80", bm.width, bm.height)));
                }
                if !night {
                    let got = rgb_pdf(&bm.data, bm.width, bm.height, 30, 40)?;
                    if !near(got, [0, 0, 255], 4) {
                        return Err(Failure::assert("disjoint-cropbox-renders", format!("{label}: got {got:?}")));
                    }
                }
            }
            (DocKind::Recovery, 3) if !night && scale == 1.0 => {
                let got = rgb_pdf(&bm.data, bm.width, bm.height, 20, 20)?;
                if !near(got, [255, 0, 0], 4) {
                    return Err(Failure::assert("jbig2-zero-run-sibling-rect", format!("{label}: got {got:?}")));
                }
            }
            (DocKind::Recovery, 4) if !night && scale == 1.0 => {
                let got = rgb_pdf(&bm.data, bm.width, bm.height, 20, 20)?;
                if !near(got, [0, 0, 255], 4) {
                    return Err(Failure::assert("oversized-indirect-bbox-sibling-rect", format!("{label}: got {got:?}")));
                }
            }
            (DocKind::Recovery, 5) if !night && scale == 1.0 => {
                let got = rgb_pdf(&bm.data, bm.width, bm.height, 32, 32)?;
                if !(55..=200).contains(&got[0]) {
                    return Err(Failure::assert("type3-dag-shading-range", format!("{label}: got {got:?}")));
                }
            }
            (DocKind::Recovery, 6) if !night && scale == 1.0 => {
                let got = rgb_pdf(&bm.data, bm.width, bm.height, 32, 32)?;
                if !near(got, [255, 0, 255], 4) {
                    return Err(Failure::assert("stream-trailing-space-renders", format!("{label}: got {got:?}")));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct ScratchDir {
    dir: PathBuf,
}

impl ScratchDir {
    fn new(tag: &str) -> Result<Self, Failure> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("reader-tear-render-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| Failure::assert("scratch-dir", format!("{}: {e}", dir.display())))?;
        Ok(Self { dir })
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rgb_top(data: &[u8], w: u32, h: u32, x: u32, y: u32) -> Result<[u8; 3], Failure> {
    if x >= w || y >= h {
        return Err(Failure::assert("pixel-bounds", format!("({x},{y}) outside {w}x{h}")));
    }
    let i = ((y * w + x) * 4) as usize;
    Ok([data[i], data[i + 1], data[i + 2]])
}

fn rgb_pdf(data: &[u8], w: u32, h: u32, x: u32, y: u32) -> Result<[u8; 3], Failure> {
    if y >= h {
        return Err(Failure::assert("pixel-bounds", format!("pdf y={y} outside h={h}")));
    }
    rgb_top(data, w, h, x, h - 1 - y)
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol)
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
