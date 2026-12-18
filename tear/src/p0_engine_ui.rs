//! P0 engine and UI suites: engine capabilities on a rich synthetic PDF, and the real desktop app
//! driven through Rune's headless runtime.

use crate::common;
use reader_core::{CancelToken, Document};
use reader_desktop::app::App;
use reader_desktop::edit::crop;
use reader_desktop::edit::document::{self, PropsTab, Which};
use reader_desktop::edit::flatten;
use reader_desktop::edit::split_merge as desktop_split;
use reader_desktop::rune::{Env, Runtime, Tx, rune_json};
use reader_desktop::{image_export, snapshot};
use reader_export::images::{PageImageFormat, bundle_zip, extract_embedded_images, render_page_image};
use reader_ops::Bytes;
use reader_ops::edit::attachments::AttachmentSpec;
use reader_ops::edit::form_author::{count_flattenable_annotations, count_form_widgets};
use reader_ops::edit::split_merge::{
    MergeSource, SplitMode, auto_crop_boxes, build_split_part_bytes, merge_sources_to_bytes, plan_split,
};
use reader_ops::edit::{self, AssembleOptions, EditDoc, EncryptOptions, ImageInput, Op, PageSize, SaveMode, SaveOptions, annots, get_metadata};
use reader_ops::inspect::{Inspector, document_text_stats};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

const ENGINE_BUG: &str = "p0-skip-xmp-strip";
const ENGINE_HOST: &str = "p0-engine-ui";
const UI_HOST: &str = "p0-desktop-ui";
const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;
const PAGE_DIMS: [[u32; 2]; 3] = [[420, 560], [540, 380], [320, 640]];

// ---- Synthetic PDF fixtures ---------------------------------------------------------------------

struct Pdf {
    objs: Vec<Vec<u8>>,
}

impl Pdf {
    fn new() -> Pdf {
        Pdf { objs: Vec::new() }
    }

    fn set(&mut self, at: usize, body: impl Into<Vec<u8>>) {
        while self.objs.len() < at {
            self.objs.push(b"null".to_vec());
        }
        self.objs[at - 1] = body.into();
    }

    fn str(&mut self, at: usize, body: impl Into<String>) {
        self.set(at, body.into().into_bytes());
    }

    fn finish(self, info: Option<usize>) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::with_capacity(self.objs.len());
        for (i, body) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", self.objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        let info_part = info.map(|i| format!(" /Info {i} 0 R")).unwrap_or_default();
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R{info_part} >>\nstartxref\n{x}\n%%EOF\n", self.objs.len() + 1).as_bytes());
        out
    }
}

fn stream_bytes(dict: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out.extend_from_slice(b"\nendstream");
    out
}

fn test_jpeg() -> Vec<u8> {
    let (w, h) = (64u16, 64u16);
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        for x in 0..w {
            rgb.push((x * 4) as u8);
            rgb.push((y * 4) as u8);
            rgb.push(128);
        }
    }
    let mut out = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut out, 85);
    encoder.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).expect("encode fixture jpeg");
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

fn test_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    use std::io::Write as _;
    let mut raw = Vec::with_capacity(w as usize * (h as usize * 3 + 1));
    for _ in 0..h {
        raw.push(0);
        for _ in 0..w {
            raw.extend_from_slice(&rgb);
        }
    }
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw).expect("zlib fixture");
    let idat = enc.finish().expect("zlib finish");
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &idat);
    png_chunk(&mut out, b"IEND", b"");
    out
}

fn rich_pdf(jpeg: &[u8]) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(
        1,
        "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /AcroForm << /Fields [13 0 R] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 9 0 R >> >> >> /Metadata 21 0 R /Names << /EmbeddedFiles << /Names [(notes.txt) 19 0 R] >> >> >>",
    );
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>");
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 560] /CropBox [0 0 420 560] /BleedBox [10 10 410 550] /TrimBox [20 20 400 540] /ArtBox [30 30 390 530] /Resources << /Font << /F1 9 0 R >> >> /Contents 6 0 R /Annots [13 0 R 15 0 R 17 0 R] >>",
    );
    p.str(
        4,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 540 380] /CropBox [0 0 540 380] /BleedBox [10 10 530 370] /TrimBox [20 20 520 360] /ArtBox [30 30 510 350] /Resources << /Font << /F1 9 0 R >> /XObject << /Im1 18 0 R >> >> /Contents 7 0 R >>",
    );
    p.str(
        5,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 640] /CropBox [0 0 320 640] /BleedBox [10 10 310 630] /TrimBox [20 20 300 620] /ArtBox [30 30 290 610] /Resources << /Font << /F1 9 0 R >> >> /Contents 8 0 R >>",
    );
    p.set(
        6,
        stream_bytes(
            "",
            b"0.2 0.3 0.5 rg\nBT /F1 20 Tf 40 470 Td (Reader engine fixture page one) Tj ET\n0.8 0.2 0.2 rg 40 70 140 36 re f\n",
        ),
    );
    p.set(
        7,
        stream_bytes(
            "",
            b"BT /F1 18 Tf 60 330 Td (Page two with embedded image) Tj ET\nq 160 0 0 120 80 140 cm /Im1 Do Q\n",
        ),
    );
    p.set(
        8,
        stream_bytes(
            "",
            b"BT /F1 16 Tf 40 560 Td (Page three closing words) Tj ET\n0.1 0.6 0.4 rg 40 80 100 40 re f\n",
        ),
    );
    p.str(9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(10, "<< /Type /Outlines /First 11 0 R /Last 12 0 R /Count 2 >>");
    p.str(11, "<< /Title (First Part) /Parent 10 0 R /Dest [3 0 R /Fit] /Next 12 0 R >>");
    p.str(12, "<< /Title (Second Part) /Parent 10 0 R /Dest [5 0 R /Fit] /Prev 11 0 R >>");
    p.str(
        13,
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (client) /V (Ada Lovelace) /DA (/Helv 12 Tf 0 g) /Rect [60 380 260 404] /P 3 0 R /F 4 /AP << /N 14 0 R >> >>",
    );
    p.set(
        14,
        stream_bytes(
            "/Type /XObject /Subtype /Form /BBox [0 0 200 24] /Resources << /Font << /Helv 9 0 R >> >>",
            b"BT /Helv 12 Tf 2 6 Td (Ada Lovelace) Tj ET",
        ),
    );
    p.str(
        15,
        "<< /Type /Annot /Subtype /Highlight /Rect [40 300 220 330] /Contents (Marked passage) /T (Reviewer) /P 3 0 R /F 4 /AP << /N 16 0 R >> >>",
    );
    p.set(
        16,
        stream_bytes(
            "/Type /XObject /Subtype /Form /BBox [0 0 180 30] /Resources << >>",
            b"1 0.9 0.2 rg 0 0 180 30 re f",
        ),
    );
    p.str(17, "<< /Type /Annot /Subtype /Link /Rect [40 340 240 368] /Border [0 0 0] /Dest [4 0 R /Fit] >>");
    p.set(
        18,
        stream_bytes(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
            jpeg,
        ),
    );
    p.str(
        19,
        "<< /Type /Filespec /F (notes.txt) /UF (notes.txt) /Desc (Fixture notes) /EF << /F 20 0 R /UF 20 0 R >> >>",
    );
    let attachment_body = b"fixture attachment\n";
    p.set(
        20,
        stream_bytes(
            &format!("/Type /EmbeddedFile /Subtype /text#2Fplain /Params << /Size {} >>", attachment_body.len()),
            attachment_body,
        ),
    );
    let xmp = b"<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"urn:fixture:meta\"><rdf:RDF xmlns:rdf=\"urn:fixture:rdf\"><rdf:Description rdf:about=\"\" xmlns:dc=\"urn:fixture:dc\"><dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Reader P0 Fixture</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";
    p.set(21, stream_bytes("/Type /Metadata /Subtype /XML", xmp));
    p.str(
        22,
        "<< /Title (Reader P0 Fixture) /Author (Tear Suite) /Subject (Engine UI) /Keywords (p0, engine, ui) /Creator (Reader Tear) /Producer (Tear Harness) /CreationDate (D:20261218000000Z) >>",
    );
    p.finish(Some(22))
}

fn small_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R >>");
    p.str(4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 350 450] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>");
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.set(6, stream_bytes("", b"BT /F1 14 Tf 30 320 Td (Second source page one) Tj ET"));
    p.set(7, stream_bytes("", b"BT /F1 14 Tf 30 350 Td (Second source page two) Tj ET"));
    p.finish(None)
}

// ---- Engine host -------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Core {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub has_xmp: bool,
    pub widgets: usize,
    pub flattenable: usize,
    pub links: usize,
    pub attachments: Vec<String>,
    pub pages: Vec<[u32; 2]>,
    pub boxed: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    pub state: Core,
    pub history: usize,
    pub can_undo: bool,
    pub can_redo: bool,
}

fn initial_core() -> Core {
    Core {
        title: Some("Reader P0 Fixture".into()),
        author: Some("Tear Suite".into()),
        subject: Some("Engine UI".into()),
        keywords: Some("p0, engine, ui".into()),
        has_xmp: true,
        widgets: 1,
        flattenable: 1,
        links: 1,
        attachments: vec!["notes.txt".into()],
        pages: PAGE_DIMS.to_vec(),
        boxed: vec![true, true, true],
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    StripMetadata,
    EncryptGranular { owner_only: bool, print: bool, copy: bool, modify: bool, annotate: bool, fill_forms: bool, assemble: bool },
    Flatten { forms: bool, annotations: bool },
    ExportPageImage { page: usize, fmt: u8, dpi: u16 },
    ExtractEmbeddedImages { decode_to_png: bool },
    SplitDocument { mode: u8 },
    ReversePages,
    MergeAndCreateImages,
    InspectTabsAndAttachment { add: bool },
    AutoCropTrim,
    RegionSnapshot { scale: u8 },
    Undo,
    Redo,
}

pub struct EngineApp {
    doc: EditDoc,
    small: Vec<u8>,
    pngs: [Vec<u8>; 2],
}

fn fail_on(name: &str, cond: bool, message: impl Into<String>) -> Result<(), Failure> {
    if cond { Err(Failure::assert(name, message)) } else { Ok(()) }
}

fn doc_bytes(doc: &EditDoc) -> Result<Vec<u8>, Failure> {
    common::ok("to-bytes", doc.to_bytes(&SaveOptions { new_file: true, ..Default::default() }))
}

fn open_inspector(bytes: Vec<u8>, password: Option<&str>) -> Result<Inspector, Failure> {
    common::ok("inspector-open", Inspector::open(Arc::new(Bytes::Owned(bytes)), password))
}

fn page_dims(doc: &EditDoc) -> Result<Vec<[u32; 2]>, Failure> {
    let mut out = Vec::new();
    for i in 0..doc.page_count() {
        let r = common::ok("page", doc.page(i))?;
        let arr = doc
            .inherited(r, b"MediaBox")
            .map(|o| doc.resolve(&o))
            .and_then(|o| o.as_array().cloned())
            .unwrap_or_default();
        let vals: Vec<f64> = arr.iter().filter_map(|x| doc.resolve(x).as_f64()).collect();
        if vals.len() < 4 {
            return Err(Failure::assert("media-box", format!("page {i} has no MediaBox")));
        }
        let w = (vals[2] - vals[0]).abs().round() as u32;
        let h = (vals[3] - vals[1]).abs().round() as u32;
        out.push([w, h]);
    }
    Ok(out)
}

fn link_count(doc: &EditDoc) -> Result<usize, Failure> {
    let mut n = 0;
    for p in 0..doc.page_count() {
        let list = common::ok("list-annots", annots::list(doc, p))?;
        n += list.iter().filter(|a| a.subtype == "Link").count();
    }
    Ok(n)
}

fn attachment_names(insp: &Inspector) -> Vec<String> {
    let mut names: Vec<String> = insp.attachments().into_iter().map(|a| a.filename).collect();
    names.sort();
    names
}

fn snap_of(doc: &EditDoc) -> Result<Observed, Failure> {
    let m = get_metadata(doc, false);
    let bytes = doc_bytes(doc)?;
    let insp = open_inspector(bytes, None)?;
    let mut boxed = Vec::new();
    for p in 0..insp.page_count() {
        let f = common::ok("page-facts", insp.page_facts(p))?;
        boxed.push(f.trim_box.is_some() && f.bleed_box.is_some() && f.art_box.is_some());
    }
    Ok(Observed {
        state: Core {
            title: m.title,
            author: m.author,
            subject: m.subject,
            keywords: m.keywords,
            has_xmp: m.has_xmp,
            widgets: count_form_widgets(doc),
            flattenable: count_flattenable_annotations(doc),
            links: link_count(doc)?,
            attachments: attachment_names(&insp),
            pages: page_dims(doc)?,
            boxed,
        },
        history: doc.history().len(),
        can_undo: doc.can_undo(),
        can_redo: doc.can_redo(),
    })
}

fn png_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG")
}

fn jpeg_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

fn webp_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

pub struct EngineHost;

impl Host for EngineHost {
    type App = EngineApp;
    type Action = Action;
    type Reply = Observed;
    type Snap = Observed;

    fn open(&self, _ctx: &HostCtx) -> Result<EngineApp, Failure> {
        let jpeg = test_jpeg();
        let pdf = rich_pdf(&jpeg);
        let doc = common::ok("open-fixture", edit::open(Arc::new(Bytes::Owned(pdf)), None, None))?;
        let small = small_pdf();
        let pngs = [test_png(8, 8, [220, 40, 40]), test_png(10, 12, [40, 120, 220])];
        Ok(EngineApp { doc, small, pngs })
    }

    fn act(&self, app: &mut EngineApp, action: Action, ctx: &HostCtx) -> Result<Observed, Failure> {
        match action {
            Action::StripMetadata => {
                let planted = ctx.bug.as_deref() == Some(ENGINE_BUG);
                let before_bytes = doc_bytes(&app.doc)?;
                let before_insp = open_inspector(before_bytes, None)?;
                let before_outline = before_insp.outline().len();
                let before_widgets = count_form_widgets(&app.doc);
                let before_attachments = attachment_names(&before_insp);
                common::ok(
                    "strip-metadata",
                    app.doc.apply(Op::SetMetadata { changes: vec![], clear: true, strip_xmp: !planted }),
                )?;
                let m = get_metadata(&app.doc, false);
                fail_on(
                    "strip-info",
                    m.title.is_some() || m.author.is_some() || m.subject.is_some() || m.keywords.is_some(),
                    format!("info metadata survived stripping: {:?}", (m.title, m.author, m.subject, m.keywords)),
                )?;
                fail_on("strip-xmp", m.has_xmp, "XMP packet survived metadata stripping")?;
                let after_bytes = doc_bytes(&app.doc)?;
                let after_insp = open_inspector(after_bytes, None)?;
                let after_outline = after_insp.outline().len();
                let after_widgets = count_form_widgets(&app.doc);
                let after_attachments = attachment_names(&after_insp);
                fail_on(
                    "strip-preserves",
                    after_outline != before_outline || after_widgets != before_widgets || after_attachments != before_attachments,
                    format!(
                        "outline/forms/attachments changed by metadata strip: outline {before_outline}->{after_outline}, widgets {before_widgets}->{after_widgets}, attachments {before_attachments:?}->{after_attachments:?}"
                    ),
                )?;
            }
            Action::EncryptGranular { owner_only, print, copy, modify, annotate, fill_forms, assemble } => {
                let opts = EncryptOptions {
                    user_password: if owner_only { String::new() } else { "user-secret".into() },
                    owner_password: "owner-secret".into(),
                    print,
                    print_high_quality: print,
                    modify,
                    copy,
                    annotate,
                    fill_forms,
                    accessibility: copy,
                    assemble,
                    encrypt_metadata: true,
                };
                let bytes = common::ok(
                    "encrypt-save",
                    app.doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(opts), ..Default::default() }),
                )?;
                let password = if owner_only { None } else { Some("user-secret") };
                let insp = open_inspector(bytes, password)?;
                let sec = insp.security().ok_or_else(|| Failure::assert("encrypt-security", "saved encrypted copy reports no security"))?;
                fail_on("encrypt-method", sec.method != "AES-256", format!("expected AES-256, got {}", sec.method))?;
                fail_on("encrypt-user-password", sec.user_password != !owner_only, format!("user_password={}, owner_only={owner_only}", sec.user_password))?;
                let p = &sec.permissions;
                fail_on("encrypt-print", p.print != print, format!("print: got {}, wanted {print}", p.print))?;
                fail_on("encrypt-print-hq", p.print_high_quality != print, format!("print_high_quality: got {}, wanted {print}", p.print_high_quality))?;
                fail_on("encrypt-modify", p.modify != modify, format!("modify: got {}, wanted {modify}", p.modify))?;
                fail_on("encrypt-copy", p.copy != copy, format!("copy: got {}, wanted {copy}", p.copy))?;
                fail_on("encrypt-annotate", p.annotate != annotate, format!("annotate: got {}, wanted {annotate}", p.annotate))?;
                let want_fill = fill_forms || annotate;
                fail_on("encrypt-fill-forms", p.fill_forms != want_fill, format!("fill_forms: got {}, wanted {want_fill}", p.fill_forms))?;
                fail_on("encrypt-accessibility", p.accessibility != copy, format!("accessibility: got {}, wanted {copy}", p.accessibility))?;
                let want_assemble = assemble || modify;
                fail_on("encrypt-assemble", p.assemble != want_assemble, format!("assemble: got {}, wanted {want_assemble}", p.assemble))?;
            }
            Action::Flatten { forms, annotations } => {
                let before_widgets = count_form_widgets(&app.doc);
                let before_flat = count_flattenable_annotations(&app.doc);
                let before_links = link_count(&app.doc)?;
                common::ok("flatten", app.doc.apply(Op::Flatten { forms, annotations, pages: None }))?;
                let after_widgets = count_form_widgets(&app.doc);
                let after_flat = count_flattenable_annotations(&app.doc);
                let after_links = link_count(&app.doc)?;
                if forms {
                    fail_on("flatten-forms", after_widgets != 0, format!("{after_widgets} form widgets remain after flattening"))?;
                } else {
                    fail_on("flatten-forms-kept", after_widgets != before_widgets, format!("form widgets changed without flattening: {before_widgets}->{after_widgets}"))?;
                }
                if annotations {
                    fail_on("flatten-annotations", after_flat != 0, format!("{after_flat} annotations remain after flattening"))?;
                } else {
                    fail_on("flatten-annotations-kept", after_flat != before_flat, format!("annotations changed without flattening: {before_flat}->{after_flat}"))?;
                }
                fail_on("flatten-links-kept", after_links != before_links, format!("links changed by flattening: {before_links}->{after_links}"))?;
            }
            Action::ExportPageImage { page, fmt, dpi } => {
                let bytes = doc_bytes(&app.doc)?;
                let doc = common::ok("render-open", Document::from_bytes(bytes, None))?;
                let page = page % doc.page_count();
                let format = match fmt {
                    0 => PageImageFormat::Png,
                    1 => PageImageFormat::Jpeg,
                    _ => PageImageFormat::Webp,
                };
                let (img, w, h) = common::ok(
                    "render-page",
                    render_page_image(&doc, page, f32::from(dpi), None, format, 85, &CancelToken::new()),
                )?;
                let magic_ok = match format {
                    PageImageFormat::Png => png_magic(&img),
                    PageImageFormat::Jpeg => jpeg_magic(&img),
                    PageImageFormat::Webp => webp_magic(&img),
                };
                fail_on("render-magic", !magic_ok, format!("render page {page} fmt {fmt} has wrong magic bytes"))?;
                fail_on("render-size", w == 0 || h == 0, format!("render returned empty image {w}x{h} for page {page}"))?;
            }
            Action::ExtractEmbeddedImages { decode_to_png } => {
                let bytes = doc_bytes(&app.doc)?;
                let insp = open_inspector(bytes, None)?;
                let pages: Vec<usize> = (0..insp.page_count()).collect();
                let entries = common::ok(
                    "extract-images",
                    extract_embedded_images(&insp, &pages, decode_to_png, false, &CancelToken::new()),
                )?;
                fail_on("extract-empty", entries.is_empty(), "no embedded images extracted")?;
                for (name, img) in &entries {
                    let ok = if decode_to_png { png_magic(img) } else { jpeg_magic(img) || png_magic(img) };
                    fail_on("extract-image-bytes", !ok, format!("extracted image {name} has invalid bytes"))?;
                }
                let zip = common::ok("bundle-zip", bundle_zip(&entries))?;
                fail_on("zip-magic", zip.len() < 4 || &zip[..4] != b"PK\x03\x04", "bundle is not a ZIP archive")?;
                fail_on("zip-eocd", !zip.windows(4).any(|w| w == b"PK\x05\x06"), "ZIP archive has no end-of-central-directory record")?;
            }
            Action::SplitDocument { mode } => {
                let bytes = doc_bytes(&app.doc)?;
                let insp = open_inspector(bytes, None)?;
                let page_count = insp.page_count();
                let split_mode = match mode {
                    0 => SplitMode::Every(1),
                    1 => SplitMode::At(vec![2]),
                    _ => SplitMode::ByOutline,
                };
                let outline_starts: Vec<(usize, String)> = insp
                    .outline()
                    .into_iter()
                    .filter_map(|e| e.page.map(|p| (p, e.title)))
                    .collect();
                let parts = common::ok("plan-split", plan_split(page_count, &split_mode, &outline_starts))?;
                fail_on("split-empty", parts.is_empty(), "split produced no parts")?;
                let total: usize = parts.iter().map(|p| p.pages.len()).sum();
                fail_on("split-count", total != page_count, format!("split parts cover {total} pages, document has {page_count}"))?;
                for part in &parts {
                    let part_bytes = common::ok("split-build", build_split_part_bytes(&app.doc, &part.pages))?;
                    let part_insp = open_inspector(part_bytes.clone(), None)?;
                    fail_on(
                        "split-part-pages",
                        part_insp.page_count() != part.pages.len(),
                        format!("split part {} has {} pages, wanted {}", part.index, part_insp.page_count(), part.pages.len()),
                    )?;
                    common::ok("split-part-doc", Document::from_bytes(part_bytes, None))?;
                }
            }
            Action::ReversePages => {
                let before = page_dims(&app.doc)?;
                let mut picks = app.doc.picks();
                picks.reverse();
                common::ok("reverse-pages", app.doc.apply(Op::SetPages { picks, options: AssembleOptions::default() }))?;
                let after = page_dims(&app.doc)?;
                let mut expected = before.clone();
                expected.reverse();
                fail_on("reverse-order", after != expected, format!("page sizes after reverse {after:?}, expected {expected:?}"))?;
            }
            Action::MergeAndCreateImages => {
                let main_bytes = doc_bytes(&app.doc)?;
                let main_pages = app.doc.page_count();
                let sources = [
                    MergeSource { bytes: Arc::new(Bytes::Owned(main_bytes)), password: None, pages: None },
                    MergeSource { bytes: Arc::new(Bytes::Owned(app.small.clone())), password: None, pages: None },
                ];
                let (merged, total) = common::ok("merge", merge_sources_to_bytes(&sources))?;
                fail_on("merge-count", total != main_pages + 2, format!("merge reports {total} pages, wanted {}", main_pages + 2))?;
                let merged_insp = open_inspector(merged, None)?;
                fail_on("merge-opens", merged_insp.page_count() != total, format!("merged PDF has {} pages, wanted {total}", merged_insp.page_count()))?;
                let inputs = vec![
                    ImageInput { name: "one.png".into(), bytes: app.pngs[0].clone() },
                    ImageInput { name: "two.png".into(), bytes: app.pngs[1].clone() },
                ];
                let img_doc = common::ok("images-to-pdf", edit::images_to_pdf(&inputs, PageSize::Natural))?;
                fail_on("images-pages", img_doc.page_count() != 2, format!("images_to_pdf produced {} pages, wanted 2", img_doc.page_count()))?;
                let img_bytes = common::ok("images-save", img_doc.to_bytes(&SaveOptions::default()))?;
                let img_insp = open_inspector(img_bytes, None)?;
                fail_on("images-reopen", img_insp.page_count() != 2, format!("images PDF reopened with {} pages, wanted 2", img_insp.page_count()))?;
            }
            Action::InspectTabsAndAttachment { add } => {
                let bytes = doc_bytes(&app.doc)?;
                let insp = open_inspector(bytes.clone(), None)?;
                let mut boxes_found = false;
                for p in 0..insp.page_count() {
                    let f = common::ok("page-facts", insp.page_facts(p))?;
                    if f.trim_box.is_some() && f.bleed_box.is_some() && f.art_box.is_some() {
                        boxes_found = true;
                    }
                }
                fail_on("page-boxes", !boxes_found, "no page reports TrimBox, BleedBox and ArtBox")?;
                let all_pages: Vec<usize> = (0..insp.page_count()).collect();
                let fonts = insp.fonts(&all_pages);
                fail_on("inspect-fonts", fonts.is_empty(), "Inspector::fonts returned no fonts")?;
                let doc = common::ok("stats-open", Document::from_bytes(bytes, None))?;
                let stats = common::ok("text-stats", document_text_stats(&doc, &CancelToken::new()))?
                    .ok_or_else(|| Failure::assert("text-stats", "text stats were cancelled"))?;
                fail_on("text-stats-words", stats.0 == 0 || stats.1 == 0, format!("text stats words={} chars={}", stats.0, stats.1))?;
                if add {
                    let payload = b"extra payload bytes".to_vec();
                    let spec = AttachmentSpec {
                        name: "extra.txt".into(),
                        bytes: Arc::new(payload.clone()),
                        mime: Some("text/plain".into()),
                        description: Some("Extra fixture file".into()),
                        relationship: Some("Data".into()),
                        page: None,
                        rect: None,
                    };
                    common::ok("add-attachment", app.doc.apply(Op::AddAttachment { spec }))?;
                    let after = open_inspector(doc_bytes(&app.doc)?, None)?;
                    let atts = after.attachments();
                    let pos = atts
                        .iter()
                        .position(|a| a.filename == "extra.txt")
                        .ok_or_else(|| Failure::assert("add-attachment-listed", "added attachment is missing from Inspector"))?;
                    let got = common::ok("attachment-bytes", after.attachment_bytes(atts[pos].index))?;
                    fail_on("attachment-roundtrip", got != payload, "attachment bytes changed in round trip")?;
                } else {
                    let names = attachment_names(&insp);
                    let target = if names.iter().any(|n| n == "extra.txt") { "extra.txt" } else { "notes.txt" };
                    common::ok("remove-attachment", app.doc.apply(Op::RemoveAttachment { name: target.into() }))?;
                    let after = open_inspector(doc_bytes(&app.doc)?, None)?;
                    let remaining = attachment_names(&after);
                    fail_on(
                        "remove-attachment-gone",
                        remaining.iter().any(|n| n == target),
                        format!("attachment {target} remained after removal: {remaining:?}"),
                    )?;
                }
            }
            Action::AutoCropTrim => {
                let bytes = doc_bytes(&app.doc)?;
                let doc = common::ok("crop-open", Document::from_bytes(bytes, None))?;
                let boxes = common::ok("auto-crop", auto_crop_boxes(&doc, &[0], 6.0))?;
                common::ok("crop-apply", app.doc.apply(Op::Crop { boxes: boxes.clone() }))?;
                if !boxes.is_empty() {
                    let insp = open_inspector(doc_bytes(&app.doc)?, None)?;
                    for (p, _) in &boxes {
                        let f = common::ok("crop-facts", insp.page_facts(*p))?;
                        let m = f.media_box;
                        let c = f.crop_box;
                        let inside = c[0] > m[0] + 0.25 && c[1] > m[1] + 0.25 && c[2] < m[2] - 0.25 && c[3] < m[3] - 0.25;
                        fail_on("crop-inside", !inside, format!("crop box {c:?} is not strictly inside media box {m:?}"))?;
                    }
                }
            }
            Action::RegionSnapshot { scale } => {
                let factor = match scale {
                    0 => 1u32,
                    1 => 2u32,
                    _ => 4u32,
                };
                let dpi = 72.0 * factor as f32;
                let bytes = doc_bytes(&app.doc)?;
                let doc = common::ok("region-open", Document::from_bytes(bytes, None))?;
                let (png, w, h) = common::ok(
                    "region-render",
                    render_page_image(&doc, 0, dpi, Some([20.0, 20.0, 180.0, 140.0]), PageImageFormat::Png, 100, &CancelToken::new()),
                )?;
                fail_on("region-magic", !png_magic(&png), "region snapshot is not a PNG")?;
                let want_w = 160 * factor;
                let want_h = 120 * factor;
                fail_on("region-size", w != want_w || h != want_h, format!("region snapshot {w}x{h}, expected {want_w}x{want_h}"))?;
            }
            Action::Undo => {
                if app.doc.can_undo() {
                    common::ok("undo", app.doc.undo())?;
                }
            }
            Action::Redo => {
                if app.doc.can_redo() {
                    common::ok("redo", app.doc.redo())?;
                }
            }
        }
        snap_of(&app.doc)
    }

    fn observe(&self, app: &EngineApp, _ctx: &HostCtx) -> Option<Observed> {
        snap_of(&app.doc).ok()
    }
}

// ---- Engine test -------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Model {
    cur: Core,
    undo: Vec<Core>,
    redo: Vec<Core>,
}

fn expected_observed(m: &Model) -> Observed {
    Observed {
        state: m.cur.clone(),
        history: m.undo.len(),
        can_undo: !m.undo.is_empty(),
        can_redo: !m.redo.is_empty(),
    }
}

pub struct EngineUiTest;

fn check_observed(reply: Value, w: &World<'_, Model>) -> Result<(), Failure> {
    let observed: Observed = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
    let expected = expected_observed(w.state);
    expect_eq!("state", observed.state, expected.state);
    expect_eq!("history", observed.history, expected.history);
    expect_eq!("can-undo", observed.can_undo, expected.can_undo);
    expect_eq!("can-redo", observed.can_redo, expected.can_redo);
    Ok(())
}

impl Test for EngineUiTest {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: ENGINE_HOST.into(),
            description: Some("P0 engine capabilities on a rich synthetic PDF: metadata/XMP stripping, granular encryption, flatten, page images, embedded images, split, reverse, merge/create, inspect tabs and attachments, auto-crop, region snapshots and undo/redo".into()),
            max_steps: Some(18),
            bug: Some(ENGINE_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(ENGINE_HOST, EngineHost)
    }

    fn state(&self) -> Model {
        Model { cur: initial_core(), undo: Vec::new(), redo: Vec::new() }
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut c = Vec::new();
        c.push(Choice::exact(Action::StripMetadata).weight(6));
        for (owner_only, print, copy, modify, annotate, fill_forms, assemble) in [
            (true, true, false, false, true, true, false),
            (false, false, true, true, false, false, true),
            (true, false, true, false, false, true, true),
            (false, true, true, false, true, false, false),
        ] {
            c.push(Choice::exact(Action::EncryptGranular { owner_only, print, copy, modify, annotate, fill_forms, assemble }).weight(2));
        }
        for (forms, annotations) in [(true, false), (false, true), (true, true), (false, false)] {
            c.push(Choice::exact(Action::Flatten { forms, annotations }).weight(2));
        }
        for page in 0..3usize {
            for fmt in 0..3u8 {
                let dpi = if (page + fmt as usize) % 2 == 0 { 72 } else { 150 };
                c.push(Choice::exact(Action::ExportPageImage { page, fmt, dpi }).weight(1));
            }
        }
        c.push(Choice::exact(Action::ExtractEmbeddedImages { decode_to_png: false }).weight(2));
        c.push(Choice::exact(Action::ExtractEmbeddedImages { decode_to_png: true }).weight(2));
        for mode in 0..3u8 {
            c.push(Choice::exact(Action::SplitDocument { mode }).weight(2));
        }
        c.push(Choice::exact(Action::ReversePages).weight(2));
        c.push(Choice::exact(Action::MergeAndCreateImages).weight(2));
        c.push(Choice::exact(Action::InspectTabsAndAttachment { add: true }).weight(2));
        if !m.cur.attachments.is_empty() {
            c.push(Choice::exact(Action::InspectTabsAndAttachment { add: false }).weight(2));
        }
        if m.cur.boxed.iter().filter(|b| **b).count() > 1 {
            c.push(Choice::exact(Action::AutoCropTrim).weight(2));
        }
        for scale in 0..3u8 {
            c.push(Choice::exact(Action::RegionSnapshot { scale }).weight(2));
        }
        if !m.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(5));
        }
        if !m.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(4));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::Undo => {
                if let Some(prev) = m.undo.pop() {
                    let now = std::mem::replace(&mut m.cur, prev);
                    m.redo.push(now);
                }
            }
            Action::Redo => {
                if let Some(next) = m.redo.pop() {
                    let now = std::mem::replace(&mut m.cur, next);
                    m.undo.push(now);
                }
            }
            Action::StripMetadata => {
                m.undo.push(m.cur.clone());
                m.redo.clear();
                m.cur.title = None;
                m.cur.author = None;
                m.cur.subject = None;
                m.cur.keywords = None;
                m.cur.has_xmp = false;
            }
            Action::EncryptGranular { .. } | Action::ExportPageImage { .. } | Action::ExtractEmbeddedImages { .. } | Action::SplitDocument { .. } | Action::MergeAndCreateImages { .. } | Action::RegionSnapshot { .. } => {}
            Action::Flatten { forms, annotations } => {
                m.undo.push(m.cur.clone());
                m.redo.clear();
                if *forms {
                    m.cur.widgets = 0;
                }
                if *annotations {
                    m.cur.flattenable = 0;
                }
            }
            Action::ReversePages => {
                m.undo.push(m.cur.clone());
                m.redo.clear();
                m.cur.pages.reverse();
                m.cur.boxed.reverse();
            }
            Action::InspectTabsAndAttachment { add } => {
                m.undo.push(m.cur.clone());
                m.redo.clear();
                if *add {
                    if !m.cur.attachments.iter().any(|n| n == "extra.txt") {
                        m.cur.attachments.push("extra.txt".into());
                        m.cur.attachments.sort();
                    }
                } else {
                    let target = if m.cur.attachments.iter().any(|n| n == "extra.txt") { "extra.txt" } else { "notes.txt" };
                    m.cur.attachments.retain(|n| n != target);
                }
            }
            Action::AutoCropTrim => {
                m.undo.push(m.cur.clone());
                m.redo.clear();
                if let Some(first) = m.cur.boxed.first_mut() {
                    *first = false;
                }
            }
        }
        w.send(ENGINE_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        check_observed(reply, w)
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap = w.snapshot(ENGINE_HOST).cloned().ok_or_else(|| Failure::assert("check", "engine host has no snapshot"))?;
        check_observed(snap, w)
    }
}

// ---- Desktop UI host and test ------------------------------------------------------------------

type UiRt = Runtime<App>;
type UiJob = Box<dyn FnOnce(&mut UiRt) -> Result<UiSnap, String> + Send>;

enum UiCmd {
    Run(UiJob, Sender<Result<UiSnap, String>>),
    Close(Sender<()>),
}

pub struct Desktop {
    tx: Sender<UiCmd>,
    join: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl Desktop {
    fn start(dir: PathBuf) -> Result<Desktop, Failure> {
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let owner_dir = dir.clone();
        let join = std::thread::Builder::new()
            .name("p0-desktop-ui".into())
            .spawn(move || ui_owner(owner_dir, rx, ready))
            .map_err(|e| Failure::assert("p0-ui/thread", e.to_string()))?;
        built.recv().map_err(|_| Failure::assert("p0-ui/open", "the app thread stopped while starting"))??;
        Ok(Desktop { tx, join: Some(join), dir })
    }

    fn run<F>(&self, f: F) -> Result<UiSnap, String>
    where
        F: FnOnce(&mut UiRt) -> Result<UiSnap, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx.send(UiCmd::Run(Box::new(f), out)).map_err(|_| "the app thread is gone".to_string())?;
        reply.recv().map_err(|_| "the app thread stopped".to_string())?
    }

    fn close(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(UiCmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.close();
    }
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic in the app".to_string()
    }
}

fn ui_owner(dir: PathBuf, rx: Receiver<UiCmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt
    }));
    let mut rt = match built {
        Ok(rt) => rt,
        Err(payload) => {
            let _ = ready.send(Err(Failure::assert("p0-ui/start", panic_text(payload))));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            UiCmd::Run(job, out) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt))).unwrap_or_else(|p| Err(panic_text(p)));
                let _ = out.send(result);
            }
            UiCmd::Close(out) => {
                drop(rt);
                let _ = out.send(());
                return;
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum UiAction {
    OpenFixture,
    PropsInfo,
    PropsSecurity,
    PropsFonts,
    PropsAttachments,
    PropsPageBoxes,
    ToggleStrip,
    EncryptOpen,
    EncryptRestrict,
    FlattenOpen,
    ExportImagesOpen,
    EmbeddedImagesOpen,
    SplitOpen,
    SelectOdd,
    SelectEven,
    ReversePages,
    TrimMargins,
    SnapshotOpen,
    SnapshotClose,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSnap {
    pub tabs: usize,
    pub pages: usize,
    pub selected: Vec<usize>,
    pub dc_open: Option<String>,
    pub props_tab: Option<u8>,
    pub enc_mode: Option<u8>,
    pub flatten_open: bool,
    pub image_open: Option<String>,
    pub split_open: bool,
    pub snapshot_on: bool,
    pub history: usize,
    pub trim_done: bool,
    pub trim_error: Option<String>,
    pub error: Option<String>,
    pub first_field_empty: bool,
}

fn props_tab_index(tab: PropsTab) -> u8 {
    match tab {
        PropsTab::Info => 0,
        PropsTab::Security => 1,
        PropsTab::Fonts => 2,
        PropsTab::Attachments => 3,
        PropsTab::PageBoxes => 4,
    }
}

fn collect_keys(v: &rune_json::Value, out: &mut BTreeSet<String>) {
    use rune_json::Value;
    match v {
        Value::Object(map) => {
            if let Some(Value::String(k)) = v.get("key") {
                out.insert(k.clone());
            }
            for (_, x) in map {
                collect_keys(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_keys(x, out);
            }
        }
        _ => {}
    }
}

fn page_keys(rt: &UiRt) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_keys(&rt.accessibility_json(), &mut out);
    out
}

fn require_keys(rt: &UiRt, keys: &[&str]) -> Result<(), String> {
    let present = page_keys(rt);
    for key in keys {
        if !present.contains(*key) {
            return Err(format!("UI key {key:?} is missing after action"));
        }
    }
    Ok(())
}

fn settle_ui(rt: &mut UiRt) {
    rt.invalidate();
    for _ in 0..3 {
        rt.frame(FRAME);
    }
}

fn snap_ui(rt: &UiRt) -> UiSnap {
    let s = &rt.state;
    let tab = s.tab();
    let pages = tab.and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count());
    let selected: Vec<usize> = tab.map(|t| t.edit.selected.iter().copied().collect()).unwrap_or_default();
    let dc_open = match s.edit.dc.open {
        None => None,
        Some(Which::Properties) => Some("properties".to_string()),
        Some(Which::Encrypt) => Some("encrypt".to_string()),
        Some(Which::Reduce) => Some("reduce".to_string()),
    };
    let props_tab = if s.edit.dc.open == Some(Which::Properties) {
        Some(props_tab_index(s.edit.dc.props_tab))
    } else {
        None
    };
    let enc_mode = if s.edit.dc.open == Some(Which::Encrypt) {
        Some(s.edit.dc.enc_mode as u8)
    } else {
        None
    };
    let image_open = match s.image_export.open {
        None => None,
        Some(image_export::Mode::Pages) => Some("pages".to_string()),
        Some(image_export::Mode::Embedded) => Some("embedded".to_string()),
    };
    UiSnap {
        tabs: s.tabs.len(),
        pages,
        selected,
        dc_open,
        props_tab,
        enc_mode,
        flatten_open: s.edit.fl.open,
        image_open,
        split_open: rt.find("split-mode").is_some(),
        snapshot_on: s.snapshot.on,
        history: tab.and_then(|t| t.edit.editor.as_ref()).map_or(0, |e| e.doc.history().len()),
        trim_done: s.edit.cr.trim_done.is_some(),
        trim_error: s.edit.cr.trim_error.clone(),
        error: s.edit.error.clone(),
        first_field_empty: s.edit.dc.fields[0].text.trim().is_empty(),
    }
}

fn close_transient(rt: &mut UiRt) {
    if rt.state.snapshot.on {
        snapshot::close(&mut rt.state);
    }
    if rt.state.edit.fl.open {
        flatten::close(&mut rt.state);
    }
    if rt.state.image_export.open.is_some() {
        image_export::close(&mut rt.state);
    }
    settle_ui(rt);
    if rt.find("split-cancel").is_some() {
        let _ = rt.try_click("split-cancel");
        settle_ui(rt);
    }
    if rt.find("properties-close").is_some() {
        let _ = rt.try_click("properties-close");
        settle_ui(rt);
    } else if rt.find("doc-cancel").is_some() {
        let _ = rt.try_click("doc-cancel");
        settle_ui(rt);
    }
}

fn page_dims_ui(rt: &UiRt) -> Result<Vec<[u32; 2]>, String> {
    let tab = rt.state.tab().ok_or_else(|| "no active tab".to_string())?;
    let doc = tab.doc.as_ref().ok_or_else(|| "no document".to_string())?;
    Ok(doc.page_sizes().into_iter().map(|s| [s.w.round() as u32, s.h.round() as u32]).collect())
}

fn apply_ui(rt: &mut UiRt, action: &UiAction, dir: &Path) -> Result<UiSnap, String> {
    if !matches!(action, UiAction::OpenFixture) {
        close_transient(rt);
    }
    let mut tx = Tx::default();
    match action {
        UiAction::OpenFixture => {
            rt.state.open_path(dir.join("rich.pdf"));
            settle_ui(rt);
        }
        UiAction::PropsInfo => {
            document::open_properties_tab(&mut rt.state, PropsTab::Info, false, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["doc-title", "props-strip", "doc-facts"])?;
        }
        UiAction::PropsSecurity => {
            document::open_properties_tab(&mut rt.state, PropsTab::Security, false, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["props-tabs", "props-encrypt"])?;
        }
        UiAction::PropsFonts => {
            document::open_properties_tab(&mut rt.state, PropsTab::Fonts, false, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["props-tabs", "font-row-0"])?;
        }
        UiAction::PropsAttachments => {
            document::open_properties_tab(&mut rt.state, PropsTab::Attachments, false, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["props-tabs", "attach-row-0"])?;
        }
        UiAction::PropsPageBoxes => {
            document::open_properties_tab(&mut rt.state, PropsTab::PageBoxes, false, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["props-tabs", "boxes-page", "boxes-table"])?;
        }
        UiAction::ToggleStrip => {
            document::open_properties_tab(&mut rt.state, PropsTab::Info, false, &mut tx);
            settle_ui(rt);
            if rt.state.edit.dc.fields[0].text.trim().is_empty() {
                return Err("properties did not load the fixture title".into());
            }
            rt.try_click("props-strip").map_err(|e| e.to_string())?;
            settle_ui(rt);
            if !rt.state.edit.dc.fields[0].text.trim().is_empty() {
                return Err("strip metadata did not clear the info fields".into());
            }
            rt.try_click("props-strip").map_err(|e| e.to_string())?;
            settle_ui(rt);
            if rt.state.edit.dc.fields[0].text.trim().is_empty() {
                return Err("unchecking strip metadata did not restore the info fields".into());
            }
        }
        UiAction::EncryptOpen => {
            document::open(&mut rt.state, Which::Encrypt, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["enc-mode", "doc-pw", "doc-pw2", "encrypt-ok"])?;
            if rt.state.edit.dc.enc_mode != 0 {
                return Err("encrypt open mode did not start in open-password mode".into());
            }
        }
        UiAction::EncryptRestrict => {
            document::open_encrypt_restrict(&mut rt.state, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["enc-mode", "doc-owner-pw", "doc-owner-pw2", "enc-perm-print"])?;
            if rt.state.edit.dc.enc_mode != 1 {
                return Err("encrypt restrictions mode did not open in restrictions-only mode".into());
            }
        }
        UiAction::FlattenOpen => {
            flatten::open(&mut rt.state, &mut tx);
            settle_ui(rt);
            if !rt.state.edit.fl.open {
                return Err("flatten dialog did not open".into());
            }
            require_keys(rt, &["flatten-forms", "flatten-markup", "flatten-ok"])?;
        }
        UiAction::ExportImagesOpen => {
            image_export::open_pages(&mut rt.state);
            settle_ui(rt);
            require_keys(rt, &["img-export-format", "img-export-dpi", "img-export-ok"])?;
        }
        UiAction::EmbeddedImagesOpen => {
            image_export::open_embedded(&mut rt.state);
            settle_ui(rt);
            require_keys(rt, &["embed-format", "embed-skip-small"])?;
        }
        UiAction::SplitOpen => {
            desktop_split::open_split(&mut rt.state, &mut tx);
            settle_ui(rt);
            require_keys(rt, &["split-mode", "split-every", "split-ok"])?;
        }
        UiAction::SelectOdd => {
            desktop_split::select_parity(&mut rt.state, true);
            settle_ui(rt);
            let selected: Vec<usize> = rt.state.tab().map(|t| t.edit.selected.iter().copied().collect()).unwrap_or_default();
            if selected != vec![0, 2] {
                return Err(format!("Select Odd selected {selected:?}, expected [0, 2]"));
            }
        }
        UiAction::SelectEven => {
            desktop_split::select_parity(&mut rt.state, false);
            settle_ui(rt);
            let selected: Vec<usize> = rt.state.tab().map(|t| t.edit.selected.iter().copied().collect()).unwrap_or_default();
            if selected != vec![1] {
                return Err(format!("Select Even selected {selected:?}, expected [1]"));
            }
        }
        UiAction::ReversePages => {
            let before = page_dims_ui(rt)?;
            desktop_split::reverse_pages(&mut rt.state);
            settle_ui(rt);
            let after = page_dims_ui(rt)?;
            let mut expected = before.clone();
            expected.reverse();
            if before.len() < 2 || after != expected {
                return Err(format!("Reverse Pages produced {after:?}, expected {expected:?}"));
            }
        }
        UiAction::TrimMargins => {
            let before_history = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).map_or(0, |e| e.doc.history().len());
            crop::trim_margins_direct(&mut rt.state);
            settle_ui(rt);
            let done = rt.state.edit.cr.trim_done.is_some();
            let err = rt.state.edit.cr.trim_error.is_some();
            if !done && !err {
                return Err("Trim Margins produced neither a result nor an error message".into());
            }
            if let Some(e) = &rt.state.edit.error {
                return Err(format!("Trim Margins failed: {e}"));
            }
            if done {
                let after_history = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).map_or(0, |e| e.doc.history().len());
                if after_history <= before_history {
                    return Err("Trim Margins applied without recording an edit".into());
                }
            }
        }
        UiAction::SnapshotOpen => {
            snapshot::open(&mut rt.state);
            settle_ui(rt);
            if !rt.state.snapshot.on {
                return Err("Snapshot mode did not open".into());
            }
            require_keys(rt, &["snapshot-close", "snapshot-copy", "snapshot-save"])?;
        }
        UiAction::SnapshotClose => {
            snapshot::open(&mut rt.state);
            settle_ui(rt);
            snapshot::close(&mut rt.state);
            settle_ui(rt);
            if rt.state.snapshot.on {
                return Err("Snapshot mode did not close".into());
            }
        }
    }
    let snap = snap_ui(rt);
    if snap.error.is_some() {
        return Err(format!("app reported an edit error: {:?}", snap.error));
    }
    Ok(snap)
}

pub struct DesktopUiHost;

impl Host for DesktopUiHost {
    type App = Desktop;
    type Action = UiAction;
    type Reply = UiSnap;
    type Snap = UiSnap;

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, UI_HOST)?;
        let jpeg = test_jpeg();
        let pdf = rich_pdf(&jpeg);
        std::fs::write(dir.join("rich.pdf"), pdf).map_err(|e| Failure::assert("p0-ui/fixture", e.to_string()))?;
        Desktop::start(dir)
    }

    fn act(&self, app: &mut Desktop, action: UiAction, _ctx: &HostCtx) -> Result<UiSnap, Failure> {
        let dir = app.dir.clone();
        app.run(move |rt| apply_ui(rt, &action, &dir)).map_err(|e| Failure::assert("p0-ui", e))
    }

    fn observe(&self, app: &Desktop, _ctx: &HostCtx) -> Option<UiSnap> {
        app.run(|rt| Ok(snap_ui(rt))).ok()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct UiModel {
    booted: bool,
    selected: Vec<usize>,
}

pub struct DesktopUiTest;

impl Test for DesktopUiTest {
    type State = UiModel;
    type Action = UiAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: UI_HOST.into(),
            description: Some("The real desktop app through Rune's headless runtime: properties tabs and strip metadata, encrypt modes, flatten, export images, embedded images, split, odd/even selection, reverse pages, trim margins and snapshot open/close".into()),
            max_steps: Some(12),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(UI_HOST, DesktopUiHost)
    }

    fn state(&self) -> UiModel {
        UiModel::default()
    }

    fn choices(&self, w: &World<'_, UiModel>) -> Vec<Choice<UiAction>> {
        use UiAction::*;
        if !w.state.booted {
            return vec![Choice::exact(OpenFixture)];
        }
        vec![
            Choice::exact(PropsInfo).weight(2),
            Choice::exact(PropsSecurity).weight(2),
            Choice::exact(PropsFonts).weight(2),
            Choice::exact(PropsAttachments).weight(2),
            Choice::exact(PropsPageBoxes).weight(2),
            Choice::exact(ToggleStrip).weight(2),
            Choice::exact(EncryptOpen).weight(2),
            Choice::exact(EncryptRestrict).weight(2),
            Choice::exact(FlattenOpen).weight(2),
            Choice::exact(ExportImagesOpen).weight(2),
            Choice::exact(EmbeddedImagesOpen).weight(2),
            Choice::exact(SplitOpen).weight(2),
            Choice::exact(SelectOdd).weight(2),
            Choice::exact(SelectEven).weight(2),
            Choice::exact(ReversePages).weight(2),
            Choice::exact(TrimMargins).weight(2),
            Choice::exact(SnapshotOpen).weight(2),
            Choice::exact(SnapshotClose).weight(2),
        ]
    }

    fn act(&self, w: &mut World<'_, UiModel>, action: UiAction) -> Result<(), Failure> {
        match &action {
            UiAction::OpenFixture => w.state.booted = true,
            UiAction::SelectOdd => w.state.selected = vec![0, 2],
            UiAction::SelectEven => w.state.selected = vec![1],
            _ => {}
        }
        w.send(UI_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, UiModel>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let snap: UiSnap = serde_json::from_value(reply).map_err(|e| Failure::assert("ui-reply", e.to_string()))?;
        match sent.decode::<UiAction>()? {
            UiAction::OpenFixture => {
                expect_eq!("ui-open-pages", snap.pages, 3);
                expect_eq!("ui-open-error", snap.error, None::<String>);
            }
            UiAction::PropsInfo => {
                expect_eq!("ui-props-info", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-props-info-tab", snap.props_tab, Some(0));
            }
            UiAction::PropsSecurity => {
                expect_eq!("ui-props-sec", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-props-sec-tab", snap.props_tab, Some(1));
            }
            UiAction::PropsFonts => {
                expect_eq!("ui-props-fonts", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-props-fonts-tab", snap.props_tab, Some(2));
            }
            UiAction::PropsAttachments => {
                expect_eq!("ui-props-attach", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-props-attach-tab", snap.props_tab, Some(3));
            }
            UiAction::PropsPageBoxes => {
                expect_eq!("ui-props-boxes", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-props-boxes-tab", snap.props_tab, Some(4));
            }
            UiAction::ToggleStrip => {
                expect_eq!("ui-strip-props", snap.dc_open.as_deref(), Some("properties"));
                expect_eq!("ui-strip-tab", snap.props_tab, Some(0));
                expect_eq!("ui-strip-restored", snap.first_field_empty, false);
            }
            UiAction::EncryptOpen => {
                expect_eq!("ui-enc-open", snap.dc_open.as_deref(), Some("encrypt"));
                expect_eq!("ui-enc-open-mode", snap.enc_mode, Some(0));
            }
            UiAction::EncryptRestrict => {
                expect_eq!("ui-enc-restrict", snap.dc_open.as_deref(), Some("encrypt"));
                expect_eq!("ui-enc-restrict-mode", snap.enc_mode, Some(1));
            }
            UiAction::FlattenOpen => {
                expect_eq!("ui-flatten-open", snap.flatten_open, true);
            }
            UiAction::ExportImagesOpen => {
                expect_eq!("ui-export-images", snap.image_open.as_deref(), Some("pages"));
            }
            UiAction::EmbeddedImagesOpen => {
                expect_eq!("ui-embed-images", snap.image_open.as_deref(), Some("embedded"));
            }
            UiAction::SplitOpen => {
                expect_eq!("ui-split-open", snap.split_open, true);
            }
            UiAction::SelectOdd => {
                expect_eq!("ui-select-odd", snap.selected, vec![0, 2]);
            }
            UiAction::SelectEven => {
                expect_eq!("ui-select-even", snap.selected, vec![1]);
            }
            UiAction::ReversePages => {
                expect_eq!("ui-reverse-pages", snap.pages, 3);
            }
            UiAction::TrimMargins => {
                expect_eq!("ui-trim-outcome", snap.trim_done || snap.trim_error.is_some(), true);
            }
            UiAction::SnapshotOpen => {
                expect_eq!("ui-snapshot-open", snap.snapshot_on, true);
            }
            UiAction::SnapshotClose => {
                expect_eq!("ui-snapshot-close", snap.snapshot_on, false);
            }
        }
        expect_eq!("ui-error", snap.error, None::<String>);
        expect_eq!("ui-selected", snap.selected, w.state.selected);
        Ok(())
    }

    fn check(&self, w: &World<'_, UiModel>) -> Result<(), Failure> {
        let raw = w.snapshot(UI_HOST).cloned().ok_or_else(|| Failure::assert("ui-check", "desktop host has no snapshot"))?;
        let snap: UiSnap = serde_json::from_value(raw).map_err(|e| Failure::assert("ui-check", e.to_string()))?;
        let m = &*w.state;
        expect_eq!("ui-tabs", snap.tabs, if m.booted { 1 } else { 0 });
        expect_eq!("ui-pages", snap.pages, if m.booted { 3 } else { 0 });
        expect_eq!("ui-selected", snap.selected, m.selected);
        expect_eq!("ui-error", snap.error, None::<String>);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(EngineUiTest), Box::new(DesktopUiTest)]
}
