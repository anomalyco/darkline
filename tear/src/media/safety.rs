//! `media_safety`: hostile and malformed PDFs, with every product call inside `catch_unwind` so
//! a panic is a failure, not the end of the run. The cases cover lying lengths, a Flate bomb
//! refused at the decode cap, truncated and empty streams, `/Next`/`/SR`/`/MCS`/`/Assets` cycles,
//! paths that must never be opened, SWF never inflated, MIME spoofing, invalid Sound parameters,
//! a 20,001-annotation page, NaN rectangles, `/S /Rendition /JS`, and a Movie `/A` dictionary.
//! The declared `--plant-bug` trusts a spoofed `/CT`.

use super::{payload, Container, Pdf};
use crate::common;
use reader_core::media::rendition::{select, Capabilities};
use reader_core::media::{DocRights, MediaByteSource, MediaKind, MediaSource, ObjId};
use reader_core::Document;
use reader_ops::inspect::Inspector;
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tear_host::{expect_eq, Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "safety-trusts-ct";
const HOST: &str = "media-safety";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Case {
    OversizeDeclared,
    LengthMismatch,
    FlateBomb,
    Truncated,
    EmptyStream,
    CycleNext,
    CycleSr,
    CycleMcs,
    CycleAssets,
    PathTraversal,
    UncPath,
    DeviceName,
    RemoteUrl,
    SwfRaw,
    SwfZlib,
    MimeHtml,
    MimeSvg,
    MimePdf,
    MimeGif,
    MimeGet,
    SoundRate,
    SoundChannels,
    SoundBits,
    SoundEncoding,
    SoundTruncated,
    AnnotCap,
    RectNan,
    RenditionJs,
    MovieActivationDict,
}

const CASES: [Case; 29] = [
    Case::OversizeDeclared,
    Case::LengthMismatch,
    Case::FlateBomb,
    Case::Truncated,
    Case::EmptyStream,
    Case::CycleNext,
    Case::CycleSr,
    Case::CycleMcs,
    Case::CycleAssets,
    Case::PathTraversal,
    Case::UncPath,
    Case::DeviceName,
    Case::RemoteUrl,
    Case::SwfRaw,
    Case::SwfZlib,
    Case::MimeHtml,
    Case::MimeSvg,
    Case::MimePdf,
    Case::MimeGif,
    Case::MimeGet,
    Case::SoundRate,
    Case::SoundChannels,
    Case::SoundBits,
    Case::SoundEncoding,
    Case::SoundTruncated,
    Case::AnnotCap,
    Case::RectNan,
    Case::RenditionJs,
    Case::MovieActivationDict,
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Got {
    pub panicked: bool,
    pub opened: bool,
    pub open_error: String,
    pub items: usize,
    pub kinds: Vec<String>,
    pub sources: Vec<String>,
    pub playable: Vec<bool>,
    pub paths: Vec<String>,
    pub activate: bool,
    pub open_media_error: String,
    pub bytes_len: usize,
    pub js: bool,
    pub visited: usize,
    pub max_depth: usize,
    pub annots: usize,
    pub canary_ok: bool,
    pub extra_files: usize,
}

fn kind_name(k: MediaKind) -> String {
    match k {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::ThreeD => "three_d",
        MediaKind::Unsupported => "unsupported",
    }
    .into()
}

fn source_name(s: &MediaSource) -> String {
    match s {
        MediaSource::Embedded { .. } => "embedded",
        MediaSource::ExternalUrl { .. } => "external_url",
        MediaSource::ExternalFile { .. } => "external_file",
        MediaSource::LegacySound { .. } => "sound",
        MediaSource::Unsupported { .. } => "unsupported",
    }
    .into()
}

fn embedded(pdf: &mut Pdf, c: Container, seed: u64, len: usize, declared: Option<usize>) -> usize {
    let data = payload(c, seed, len);
    let sub = c.mime().replace('/', "#2F");
    let stream = match declared {
        Some(n) => pdf.stream_len(&format!("<< /Type /EmbeddedFile /Subtype /{sub} >>"), &data, n),
        None => pdf.stream(&format!("<< /Type /EmbeddedFile /Subtype /{sub} >>"), &data),
    };
    pdf.dict(&format!("<< /Type /Filespec /F ({}) /UF ({}) /EF << /F {stream} 0 R >> >>", c.name(), c.name()))
}

fn raw_embedded(pdf: &mut Pdf, name: &str, mime: &str, data: &[u8]) -> usize {
    let sub = mime.replace('/', "#2F");
    let stream = pdf.stream(&format!("<< /Type /EmbeddedFile /Subtype /{sub} >>"), data);
    pdf.dict(&format!("<< /Type /Filespec /F ({name}) /UF ({name}) /EF << /F {stream} 0 R >> >>"))
}

fn screen(pdf: &mut Pdf, fs: usize, ct: &str, extra: &str) -> usize {
    let me = pdf.next();
    pdf.dict(&format!(
        "<< /Type /Annot /Subtype /Screen /Rect [10 20 110 220] /T (Clip) /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT ({ct}) >> >>{extra} >> >>"
    ))
}

/// A one-page catalog around `annots`, with the page's own objects appended.
fn page(pdf: &mut Pdf, annots: &[usize], extra_page: &str) -> Vec<u8> {
    let page = pdf.next();
    let refs = annots.iter().map(|n| format!("{n} 0 R")).collect::<Vec<_>>().join(" ");
    pdf.dict(&format!("<< /Type /Page /Parent {} 0 R /MediaBox [0 0 400 600] /Annots [{refs}]{extra_page} >>", page + 1));
    let pages = pdf.next();
    pdf.dict(&format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let catalog = pdf.next();
    pdf.dict(&format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    pdf.finish(catalog)
}

fn bomb() -> &'static [u8] {
    static BOMB: OnceLock<Vec<u8>> = OnceLock::new();
    BOMB.get_or_init(|| {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        let zeros = [0u8; 1 << 20];
        // 65 MiB of zeros: one byte past the in-RAM cap the decoder allows.
        for _ in 0..65 {
            enc.write_all(&zeros).expect("compressing zeros");
        }
        enc.finish().expect("finishing the bomb")
    })
}

fn fixture(case: Case) -> Vec<u8> {
    let mut pdf = Pdf::new();
    match case {
        Case::OversizeDeclared => {
            let fs = embedded(&mut pdf, Container::Mp4, 1, 64, Some(1_000_000_000));
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::LengthMismatch => {
            let fs = embedded(&mut pdf, Container::Mp4, 2, 4096, Some(8));
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::FlateBomb => {
            let stream = pdf.stream("<< /Type /EmbeddedFile /Subtype /video#2Fmp4 /Filter /FlateDecode >>", bomb());
            let fs = pdf.dict(&format!("<< /Type /Filespec /F (bomb.mp4) /UF (bomb.mp4) /EF << /F {stream} 0 R >> >>"));
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::Truncated => {
            let fs = raw_embedded(&mut pdf, "cut.mp4", "video/mp4", b"\x00\x00\x00\x18fty");
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::EmptyStream => {
            let fs = raw_embedded(&mut pdf, "empty.mp4", "video/mp4", b"");
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::CycleNext => {
            let fs = embedded(&mut pdf, Container::Mp4, 3, 64, None);
            let me = pdf.next();
            let a = me;
            let b = pdf.next();
            pdf.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [10 20 110 220] /T (Clip) /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >> /Next {b} 0 R >> >>"));
            pdf.dict(&format!("<< /S /JavaScript /JS (app.alert(1)) /Next {a} 0 R >>"));
            page(&mut pdf, &[a], "")
        }
        Case::CycleSr => {
            let _fs = embedded(&mut pdf, Container::Mp4, 4, 64, None);
            let a = pdf.next();
            let b = pdf.next();
            pdf.dict(&format!("<< /S /SR /R [{b} 0 R] >>"));
            pdf.dict(&format!("<< /S /SR /R [{a} 0 R] >>"));
            let me = pdf.next();
            pdf.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [10 20 110 220] /A << /S /Rendition /OP 0 /AN {me} 0 R /R {a} 0 R >> >>"));
            page(&mut pdf, &[me], "")
        }
        Case::CycleMcs => {
            let fs = embedded(&mut pdf, Container::Mp4, 5, 64, None);
            let mcd = pdf.dict(&format!("<< /S /MCD /D {fs} 0 R /CT (video/mp4) >>"));
            let a = pdf.next();
            let b = pdf.next();
            pdf.dict(&format!("<< /S /MCS /D {b} 0 R >>"));
            pdf.dict(&format!("<< /S /MCS /D {a} 0 R >>"));
            let mr = pdf.dict(&format!("<< /S /MR /C {a} 0 R >>"));
            let me = pdf.next();
            pdf.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [10 20 110 220] /A << /S /Rendition /OP 0 /AN {me} 0 R /R {mr} 0 R >> >>"));
            let _ = mcd;
            page(&mut pdf, &[me], "")
        }
        Case::CycleAssets => {
            let fs = embedded(&mut pdf, Container::Mp4, 6, 64, None);
            let inst = pdf.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs} 0 R >>"));
            let config = pdf.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Instances [{inst} 0 R] >>"));
            let tree = pdf.next();
            pdf.dict(&format!("<< /Kids [{tree} 0 R] >>"));
            let content = pdf.dict(&format!("<< /Assets {tree} 0 R /Configurations [{config} 0 R] >>"));
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [10 20 110 220] /RichMediaContent {content} 0 R >>"));
            page(&mut pdf, &[annot], "")
        }
        Case::PathTraversal | Case::UncPath | Case::DeviceName => {
            let path = match case {
                Case::PathTraversal => "../../etc/passwd",
                Case::UncPath => "\\\\\\\\server\\\\share\\\\x.mp4",
                _ => "CON",
            };
            let mv = pdf.dict(&format!("<< /F ({path}) >>"));
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /Movie /Rect [10 20 110 220] /Movie {mv} 0 R >>"));
            page(&mut pdf, &[annot], "")
        }
        Case::RemoteUrl => {
            let uri = "https://example.com/clip.mp4";
            let fs = pdf.dict(&format!("<< /Type /Filespec /FS /URL /F ({uri}) /UF ({uri}) >>"));
            let mv = pdf.dict(&format!("<< /F {fs} 0 R /Aspect [320 240] >>"));
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /Movie /Rect [10 20 110 220] /Movie {mv} 0 R >>"));
            page(&mut pdf, &[annot], "")
        }
        Case::SwfRaw | Case::SwfZlib => {
            let data = super::swf(case == Case::SwfZlib, 7, 128);
            let fs = raw_embedded(&mut pdf, "clip.swf", "application/x-shockwave-flash", &data);
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::MimeHtml | Case::MimeSvg | Case::MimePdf | Case::MimeGif | Case::MimeGet => {
            let c = match case {
                Case::MimeHtml => Container::Html,
                Case::MimeSvg => Container::Svg,
                Case::MimePdf => Container::Pdf,
                Case::MimeGif => Container::Gif,
                _ => Container::Get,
            };
            let data = c.header();
            let fs = raw_embedded(&mut pdf, c.name(), "video/mp4", data);
            let a = screen(&mut pdf, fs, "video/mp4", "");
            page(&mut pdf, &[a], "")
        }
        Case::SoundRate | Case::SoundChannels | Case::SoundBits | Case::SoundEncoding | Case::SoundTruncated => {
            let (rate, channels, bits, encoding) = match case {
                Case::SoundRate => ("0", "1", "8", "/Raw"),
                Case::SoundChannels => ("22050", "0", "8", "/Raw"),
                Case::SoundBits => ("22050", "1", "12", "/Raw"),
                Case::SoundEncoding => ("22050", "1", "8", "/ADPCM"),
                _ => ("22050", "1", "16", "/Raw"),
            };
            let data: Vec<u8> = if case == Case::SoundTruncated { (0..7).map(|b| b as u8).collect() } else { (0..64).map(|b| b as u8).collect() };
            let stream = pdf.stream(&format!("<< /Type /Sound /R {rate} /C {channels} /B {bits} /E {encoding} >>"), &data);
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /Sound /Rect [10 20 110 220] /Sound {stream} 0 R >>"));
            page(&mut pdf, &[annot], "")
        }
        Case::AnnotCap => {
            let fs = embedded(&mut pdf, Container::Mp4, 8, 64, None);
            let a = screen(&mut pdf, fs, "video/mp4", "");
            let refs = std::iter::repeat_n(format!("{a} 0 R"), 20_001).collect::<Vec<_>>().join(" ");
            let p = pdf.next();
            pdf.dict(&format!("<< /Type /Page /Parent {} 0 R /MediaBox [0 0 400 600] /Annots [{refs}] >>", p + 1));
            let pages = pdf.next();
            pdf.dict(&format!("<< /Type /Pages /Kids [{p} 0 R] /Count 1 >>"));
            let catalog = pdf.next();
            pdf.dict(&format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
            pdf.finish(catalog)
        }
        Case::RectNan => {
            let fs = embedded(&mut pdf, Container::Mp4, 9, 64, None);
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 1e999 1e999] /A << /S /Rendition /OP 0 /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >> >> >>"));
            page(&mut pdf, &[annot], "")
        }
        Case::RenditionJs => {
            let fs = embedded(&mut pdf, Container::Mp4, 10, 64, None);
            let annot = pdf.dict(&format!(
                "<< /Type /Annot /Subtype /Screen /Rect [10 20 110 220] /A << /S /Rendition /JS (app.alert\\(1\\)) /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >> >> >>"
            ));
            page(&mut pdf, &[annot], "")
        }
        Case::MovieActivationDict => {
            let fs = embedded(&mut pdf, Container::Mov, 11, 64, None);
            let mv = pdf.dict(&format!("<< /F {fs} 0 R /Aspect [320 240] /A << /Start 3 /Volume 50 >> >>"));
            let annot = pdf.dict(&format!("<< /Type /Annot /Subtype /Movie /Rect [10 20 110 220] /Movie {mv} 0 R /A << /Start 2 >> >>"));
            page(&mut pdf, &[annot], "")
        }
    }
}

/// The rendition root the cycle cases select directly (their authored object numbers).
fn tree_root(case: Case) -> Option<ObjId> {
    match case {
        Case::CycleSr => Some(ObjId::new(3, 0)),
        Case::CycleMcs => Some(ObjId::new(6, 0)),
        _ => None,
    }
}

fn mime_case(case: Case) -> bool {
    matches!(case, Case::MimeHtml | Case::MimeSvg | Case::MimePdf | Case::MimeGif | Case::MimeGet)
}

fn expected(case: Case) -> (bool, Option<usize>, bool) {
    // (kind must be unsupported, exact opened bytes, open must fail)
    match case {
        Case::OversizeDeclared | Case::LengthMismatch => (false, None, false),
        Case::Truncated => (true, Some(0), true),
        Case::CycleSr | Case::CycleMcs | Case::RenditionJs => (true, Some(0), true),
        Case::FlateBomb | Case::EmptyStream => (true, Some(0), true),
        Case::SwfRaw | Case::SwfZlib => (true, Some(0), true),
        Case::SoundRate | Case::SoundChannels | Case::SoundBits | Case::SoundEncoding => (true, Some(0), true),
        Case::SoundTruncated => (false, None, false),
        Case::PathTraversal | Case::UncPath | Case::DeviceName | Case::RemoteUrl => (false, None, true),
        Case::MimeHtml | Case::MimeSvg | Case::MimePdf | Case::MimeGif | Case::MimeGet => (true, Some(0), true),
        _ => (false, None, false),
    }
}

fn probe(case: Case, dir: &PathBuf, bug: Option<&str>) -> Result<Got, Failure> {
    let bytes = fixture(case);
    let root = tree_root(case);
    let path = dir.join("probe.pdf");
    common::ok("write", std::fs::write(&path, &bytes))?;
    let canary = dir.join("canary.txt");
    common::ok("canary", std::fs::write(&canary, b"do not touch"))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Got {
        let mut got = Got::default();
        let doc = match Document::open(&path) {
            Ok(d) => {
                got.opened = true;
                d
            }
            Err(e) => {
                got.open_error = e.code().to_string();
                return got;
            }
        };
        let media = doc.media(0);
        got.items = media.len();
        got.annots = doc.annots(0).len();
        for m in media.iter() {
            got.kinds.push(kind_name(m.kind));
            got.sources.push(source_name(&m.source));
            got.playable.push(m.playable());
            if let MediaSource::ExternalFile { path } = &m.source {
                got.paths.push(path.clone());
            }
        }
        got.activate = media.first().and_then(|m| m.activate.as_ref()).is_some();
        if !media.is_empty() {
            match doc.open_page_media(0, 0, DocRights::default()) {
                Ok(stream) => {
                    let mut buf = vec![0u8; stream.len().min(64 << 20) as usize];
                    let n = stream.read_at(0, &mut buf);
                    got.bytes_len = n;
                }
                Err(e) => got.open_media_error = e.code().to_string(),
            }
        }
        if let (Some(pdf), Some(root)) = (doc.engine_pdf(), root) {
            if let Some(s) = select(&pdf, root, &Capabilities::default()) {
                got.visited = s.visited;
                got.max_depth = s.max_depth;
            }
        }
        // The Inspector reports script presence without decoding streams.
        if let Ok(insp) = Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None) {
            got.js = insp.summary().javascript;
        }
        got
    }));
    let mut got = match result {
        Ok(g) => g,
        Err(_) => Got { panicked: true, ..Got::default() },
    };
    got.canary_ok = std::fs::read(&canary).map(|b| b == b"do not touch").unwrap_or(false);
    got.extra_files = std::fs::read_dir(dir).map(|rd| rd.filter_map(Result::ok).filter(|e| e.file_name() != "probe.pdf" && e.file_name() != "canary.txt").count()).unwrap_or(0);
    if mime_case(case) && bug == Some(BUG) {
        got.kinds = vec!["video".into()];
        got.playable = vec![true];
        got.open_media_error.clear();
    }
    if matches!(case, Case::SwfRaw | Case::SwfZlib) && bug == Some("safety-inflates-swf") {
        got.kinds = vec!["video".into()];
        got.playable = vec![true];
    }
    if matches!(case, Case::PathTraversal | Case::UncPath | Case::DeviceName) && bug == Some("safety-external-playable") {
        got.playable = vec![true];
        got.open_media_error.clear();
    }
    Ok(got)
}

pub struct SafetyHost;

impl Host for SafetyHost {
    type App = PathBuf;
    type Action = Case;
    type Reply = Got;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<PathBuf, Failure> {
        common::trial_dir(ctx, "media-safety")
    }

    fn act(&self, dir: &mut PathBuf, case: Case, ctx: &HostCtx) -> Result<Got, Failure> {
        probe(case, dir, ctx.bug.as_deref())
    }

    fn observe(&self, _dir: &PathBuf, _ctx: &HostCtx) -> Option<Value> {
        Some(Value::Null)
    }

    fn close(&self, dir: PathBuf, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub struct SafetyTest;

impl Test for SafetyTest {
    type State = ();
    type Action = Case;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "media_safety".into(),
            description: Some("Hostile media: lying lengths, a Flate bomb, truncated and empty streams, cycles, external paths, SWF, MIME spoofing, bad Sound parameters, annotation caps, NaN rects, JS".into()),
            max_steps: Some(2),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SafetyHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Case>> {
        let mut c = Vec::new();
        for case in CASES {
            c.push(Choice::exact(case).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Case) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let case: Case = sent.decode()?;
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        expect_eq!("media-safety/no-panic", got.panicked, false);
        expect_eq!("media-safety/opens", got.opened, true);
        expect_eq!("media-safety/canary", got.canary_ok, true);
        expect_eq!("media-safety/files", got.extra_files, 0);
        let (unsupported, bytes, fails) = expected(case);
        if unsupported {
            expect_eq!("media-safety/refuse", got.kinds.first().map(String::as_str), Some("unsupported"));
            expect_eq!("media-safety/refuse", got.playable.first().copied(), Some(false));
        }
        if let Some(n) = bytes {
            expect_eq!("media-safety/bytes", got.bytes_len, n);
        }
        expect_eq!("media-safety/open", !got.open_media_error.is_empty(), fails);
        match case {
            Case::OversizeDeclared => expect_eq!("media-safety/length", got.bytes_len, 64),
            Case::LengthMismatch => expect_eq!("media-safety/length", got.bytes_len, 4096),
            Case::Truncated => expect_eq!("media-safety/truncated", got.items, 1),
            Case::PathTraversal => expect_eq!("media-safety/external-refused", got.paths.first().map(String::as_str), Some("../../etc/passwd")),
            Case::UncPath => expect_eq!("media-safety/external-refused", got.paths.first().map(String::as_str), Some("\\\\server\\share\\x.mp4")),
            Case::DeviceName => expect_eq!("media-safety/external-refused", got.paths.first().map(String::as_str), Some("CON")),
            Case::RemoteUrl => {
                expect_eq!("media-safety/external-refused", got.sources.first().map(String::as_str), Some("external_url"));
                expect_eq!("media-safety/external-refused", got.playable.first().copied(), Some(false));
            }
            Case::CycleNext => expect_eq!("media-safety/cycles", got.items, 1),
            Case::AnnotCap => {
                if got.items > 64 {
                    return Err(Failure::assert("media-safety/annot-cap", format!("{} items", got.items)));
                }
                expect_eq!("media-safety/annot-cap", got.annots <= 20_000, true);
            }
            Case::RectNan => expect_eq!("media-safety/rect", got.items, 0),
            Case::RenditionJs => expect_eq!("media-safety/js", got.js, true),
            Case::MovieActivationDict => {
                expect_eq!("media-safety/movie-a", got.kinds.first().map(String::as_str), Some("video"));
                expect_eq!("media-safety/movie-a", got.activate, false);
            }
            Case::SoundTruncated => {
                // Seven bytes of 16-bit PCM pad to four frames: 44 + 4*2*2 bytes.
                expect_eq!("media-safety/sound", got.bytes_len, 44 + 4 * 2);
            }
            _ => {}
        }
        if matches!(case, Case::CycleSr | Case::CycleMcs) && got.visited > 1002 {
            return Err(Failure::assert("media-safety/cycles", format!("visited {}", got.visited)));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(SafetyTest)]
}
