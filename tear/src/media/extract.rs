//! `media_extract`: the four carriers listed from real bytes, their embedded clip read at every
//! offset, a legacy `/Sound` decoded to the sample table and a 44-byte WAV, and a private spill
//! file read back. Seeded synthetic PDFs cover Screen, native and wrapped RichMedia, Movie and
//! Sound, all four page rotations, annotation flags, duplicate `/Annots` entries and the
//! note/markup exclusion. The declared `--plant-bug` truncates the read clip.

use super::{fnv, payload, rotated_rect, swf, Container, Pdf};
use crate::common;
use reader_core::media::{self, DocRights, MediaByteSource, MediaKind, MediaMeta, MediaOrigin, MediaRepeat, MediaSource, MediaWindow, TempFile};
use reader_core::sound::{decode_sound, SoundEncoding, SoundParams};
use reader_core::Document;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use tear_host::{g, expect_eq, Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "extract-truncates-stream";
const HOST: &str = "media-extract";
const PAGE: (f32, f32) = (400.0, 600.0);
const RECT: [f32; 4] = [10.0, 20.0, 110.0, 220.0];
/// `/F` flags: visible, Hidden, Print, Invisible+Print, NoView, NoRotate, Hidden+NoView+Print.
const FLAGS: [i64; 7] = [0, 2, 4, 5, 6, 32, 96];
const RATES: [u32; 4] = [8_000, 11_025, 22_050, 44_100];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    /// 0 Screen, 1 RichMedia, 2 wrapped RichMedia, 3 Movie, 4 Sound.
    pub mechanism: u8,
    pub container: u8,
    pub wrapper: u8,
    /// 0 Raw/8, 1 Signed/8, 2 Raw/16, 3 Signed/16, 4 muLaw, 5 ALaw.
    pub sound: u8,
    pub channels: u8,
    pub rate: u8,
    pub flags: u8,
    pub rotation: u8,
    pub duplicate: bool,
    pub poster: bool,
    pub audio_only: bool,
    pub window: u8,
    pub seed: u64,
}

impl Recipe {
    fn container(&self) -> Container {
        Container::ALL[self.container as usize % Container::ALL.len()]
    }

    /// The sound's encoding, bit depth and ISO `/E` name.
    fn sound(&self) -> (SoundEncoding, u8, &'static str) {
        match self.sound % 6 {
            0 => (SoundEncoding::Raw, 8, "Raw"),
            1 => (SoundEncoding::Signed, 8, "Signed"),
            2 => (SoundEncoding::Raw, 16, "Raw"),
            3 => (SoundEncoding::Signed, 16, "Signed"),
            4 => (SoundEncoding::MuLaw, 8, "muLaw"),
            _ => (SoundEncoding::ALaw, 8, "ALaw"),
        }
    }

    fn channels(&self) -> u8 {
        if self.channels % 2 == 0 { 1 } else { 2 }
    }

    fn rate(&self) -> u32 {
        RATES[self.rate as usize % RATES.len()]
    }

    fn flags(&self) -> i64 {
        FLAGS[self.flags as usize % FLAGS.len()]
    }

    fn payload(&self) -> Vec<u8> {
        let len = 256 + (self.seed % 768) as usize;
        payload(self.container(), self.seed, len)
    }

    fn sound_params(&self) -> SoundParams {
        let (encoding, bits, _) = self.sound();
        SoundParams { rate: self.rate(), channels: self.channels(), bits, encoding }
    }

    fn sound_raw(&self) -> Vec<u8> {
        let params = self.sound_params();
        let frames = 8 + (self.seed % 24) as usize;
        let len = frames * params.frame_bytes();
        let mut out = Vec::with_capacity(len);
        let mut state = self.seed | 1;
        while out.len() < len {
            out.extend_from_slice(&super::splitmix(&mut state).to_le_bytes());
        }
        out.truncate(len);
        out
    }

    fn window(&self) -> MediaWindow {
        match self.window % 4 {
            1 => MediaWindow::Floating { width: 320.0, height: 240.0, title: None },
            2 => MediaWindow::Fullscreen,
            3 => MediaWindow::Hidden,
            _ => MediaWindow::Inline,
        }
    }

    fn window_name(&self) -> &'static str {
        match self.window() {
            MediaWindow::Inline => "inline",
            MediaWindow::Floating { .. } => "floating",
            MediaWindow::Fullscreen => "fullscreen",
            MediaWindow::Hidden => "hidden",
        }
    }
}

/// One listed item, rounded so JSON's floats compare exactly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub origin: String,
    pub kind: String,
    pub rect: [i32; 4],
    pub title: Option<String>,
    pub hidden: bool,
    pub poster: bool,
    pub window: String,
    pub temp: String,
    pub playable: bool,
    pub filename: Option<String>,
    pub mime: Option<String>,
    pub source: String,
    pub wrapper: Option<String>,
    pub native: bool,
    pub reason: Option<String>,
    pub volume: i32,
    pub repeat: String,
    pub start: Option<i32>,
    pub end: Option<i32>,
    pub duration: Option<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Got {
    pub items: Vec<Item>,
    pub has_markup: bool,
    pub annots: usize,
    pub notes: usize,
    pub zero_copy: bool,
    pub span_len: u64,
    pub read_ok: bool,
    pub spilled: bool,
    pub spill_read_ok: bool,
    pub spill_span_none: bool,
    pub open_error: Option<String>,
    pub data_len: usize,
    pub data_digest: u64,
    pub sound_len: Option<usize>,
    pub sound_digest: Option<u64>,
    pub wav_len: Option<usize>,
    pub wav_digest: Option<u64>,
    pub wav_header_ok: bool,
}

impl Got {
    fn empty() -> Self {
        Self {
            items: Vec::new(),
            has_markup: false,
            annots: 0,
            notes: 0,
            zero_copy: false,
            span_len: 0,
            read_ok: true,
            spilled: false,
            spill_read_ok: true,
            spill_span_none: true,
            open_error: None,
            data_len: 0,
            data_digest: 0,
            sound_len: None,
            sound_digest: None,
            wav_len: None,
            wav_digest: None,
            wav_header_ok: true,
        }
    }
}

fn mm(v: f32) -> i32 {
    (v * 1000.0).round() as i32
}

fn mime_name(mime: &str) -> String {
    mime.replace('/', "#2F")
}

fn origin_name(o: MediaOrigin) -> &'static str {
    match o {
        MediaOrigin::Screen => "screen",
        MediaOrigin::RichMedia => "richmedia",
        MediaOrigin::Movie => "movie",
        MediaOrigin::Sound => "sound",
    }
}

fn kind_name(k: MediaKind) -> &'static str {
    match k {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::ThreeD => "three_d",
        MediaKind::Unsupported => "unsupported",
    }
}

fn source_name(s: &MediaSource) -> &'static str {
    match s {
        MediaSource::Embedded { .. } => "embedded",
        MediaSource::ExternalUrl { .. } => "external_url",
        MediaSource::ExternalFile { .. } => "external_file",
        MediaSource::LegacySound { .. } => "sound",
        MediaSource::Unsupported { .. } => "unsupported",
    }
}

fn item_of(m: &reader_core::media::PageMedia) -> Item {
    let (filename, mime) = match &m.source {
        MediaSource::Embedded { filename, mime, .. } => (filename.clone(), mime.clone()),
        MediaSource::LegacySound { .. } => (None, Some("audio/wav".into())),
        _ => (None, None),
    };
    let repeat = match m.play.repeat {
        MediaRepeat::Forever => "forever".to_string(),
        MediaRepeat::Times(n) => format!("{n}"),
    };
    Item {
        origin: origin_name(m.origin).to_string(),
        kind: kind_name(m.kind).to_string(),
        rect: m.rect.map(mm),
        title: m.title.clone(),
        hidden: m.hidden,
        poster: m.poster,
        window: match m.window {
            MediaWindow::Inline => "inline",
            MediaWindow::Floating { .. } => "floating",
            MediaWindow::Fullscreen => "fullscreen",
            MediaWindow::Hidden => "hidden",
        }.to_string(),
        temp: match m.temp_file {
            TempFile::Never => "never",
            TempFile::Extract => "extract",
            TempFile::Access => "access",
            TempFile::Always => "always",
        }.to_string(),
        playable: m.playable(),
        filename,
        mime,
        source: source_name(&m.source).to_string(),
        wrapper: m.wrapper.clone(),
        native: m.native,
        reason: m.reason.clone(),
        volume: mm(m.play.volume),
        repeat,
        start: m.play.start_sec.map(|v| mm(v as f32)),
        end: m.play.end_sec.map(|v| mm(v as f32)),
        duration: m.play.duration_sec.filter(|v| v.is_finite()).map(|v| mm(v as f32)),
    }
}

/// The clip's bytes, filespec and (for wrapped RichMedia) the player SWF's filespec.
fn embedded(pdf: &mut Pdf, container: Container, seed: u64, len: usize) -> (usize, usize, Vec<u8>) {
    let data = payload(container, seed, len);
    let mut bad = data.clone();
    if let Some(first) = bad.first_mut() {
        *first ^= 0x80;
    }
    let sub = mime_name(container.mime());
    let good = pdf.stream(&format!("<< /Type /EmbeddedFile /Subtype /{sub} /Params << /Size {} >> >>", data.len()), &data);
    let fallback = pdf.stream(&format!("<< /Type /EmbeddedFile /Subtype /{sub} /Params << /Size {} >> >>", bad.len()), &bad);
    let name = container.name();
    let fs = pdf.dict(&format!("<< /Type /Filespec /F ({name}) /UF ({name}) /EF << /UF {good} 0 R /F {fallback} 0 R >> >>"));
    (fs, good, data)
}

fn poster(pdf: &mut Pdf) -> usize {
    pdf.stream("<< /Type /XObject /Subtype /Form /BBox [0 0 8 8] >>", b"0 0 0 rg 0 0 8 8 re f")
}

fn annot(pdf: &mut Pdf, recipe: &Recipe, body: String) -> usize {
    let flags = recipe.flags();
    let ap = if recipe.poster { let p = poster(pdf); format!(" /AP << /N {p} 0 R >>") } else { String::new() };
    pdf.dict(&format!("<< /Type /Annot /Rect [{} {} {} {}] /F {flags}{ap}{body} >>", RECT[0], RECT[1], RECT[2], RECT[3]))
}

fn build(recipe: &Recipe) -> (Vec<u8>, usize) {
    let mut pdf = Pdf::new();
    let c = recipe.container();
    let clip = recipe.payload();
    let annots = if recipe.mechanism == 4 {
        let (_encoding, bits, enc) = recipe.sound();
        let raw = recipe.sound_raw();
        let s = pdf.stream(&format!("<< /Type /Sound /R {} /C {} /B {bits} /E /{enc} >>", recipe.rate(), recipe.channels()), &raw);
        let mut a = annot(&mut pdf, recipe, format!(" /Subtype /Sound /T (Sound clip) /Sound {s} 0 R"));
        if recipe.duplicate {
            a = annot(&mut pdf, recipe, format!(" /Subtype /Sound /T (Sound clip) /Sound {s} 0 R"));
        }
        vec![a]
    } else if recipe.mechanism == 3 {
        let (fs, _, _) = embedded(&mut pdf, c, recipe.seed, clip.len());
        let aspect = if recipe.audio_only { String::new() } else { " /Aspect [320 240]".into() };
        let post = if recipe.poster { let p = poster(&mut pdf); format!(" /Poster {p} 0 R") } else { String::new() };
        let mv = pdf.dict(&format!("<< /F {fs} 0 R{aspect}{post} /Rotate -90 /A << /Volume 0.5 /ShowControls true /Mode /Repeat /Rate 2 >> >>"));
        vec![annot(&mut pdf, recipe, format!(" /Subtype /Movie /T (Movie clip) /Movie {mv} 0 R /A true"))]
    } else if recipe.mechanism == 0 {
        let (fs, _, _) = embedded(&mut pdf, c, recipe.seed, clip.len());
        let me = pdf.next();
        let w = match recipe.window % 4 {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => 3,
        };
        let a = annot(
            &mut pdf,
            recipe,
            format!(
                " /Subtype /Screen /T (Screen clip) /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT ({}) /P << /TF (TEMPNEVER) >> >> /P << /V 80 /C true /F 1 /D << /S /T /T << /S /S /V 2.5 >> >> /RC 2 >> /SP << /W {w} >> >> >>",
                c.mime()
            ),
        );
        vec![a]
    } else if recipe.mechanism == 1 {
        let (fs, _, _) = embedded(&mut pdf, c, recipe.seed, clip.len());
        let inst = pdf.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs} 0 R >>"));
        let config = pdf.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Name (Main) /Instances [{inst} 0 R] >>"));
        let content = pdf.dict(&format!("<< /Assets << /Names [({}) {fs} 0 R] >> /Configurations [{config} 0 R] >>", c.name()));
        let settings = pdf.dict(&format!("<< /Type /RichMediaSettings /Activation << /Condition /XA /Configuration {config} 0 R >> /Deactivation << /Condition /XD >> >>"));
        let _ = content;
        vec![annot(&mut pdf, recipe, format!(" /Subtype /RichMedia /T (Rich clip) /RichMediaContent {content} 0 R /RichMediaSettings {settings} 0 R"))]
    } else {
        let (fs, _, _) = embedded(&mut pdf, c, recipe.seed, clip.len());
        // The wrapper's own asset is an SWF; its FlashVars names the clip's asset key.
        let (swf_fs, ..) = {
            let data = swf(recipe.wrapper == 2, recipe.seed ^ 0x51f, 64);
            let s = pdf.stream("<< /Type /EmbeddedFile /Subtype /application#2Fx-shockwave-flash >>", &data);
            let name = match recipe.wrapper % 3 {
                1 => "player.swf",
                2 => "VPlayer.swf",
                _ => "VPlayer.swf",
            };
            (pdf.dict(&format!("<< /Type /Filespec /F ({name}) /UF ({name}) /EF << /F {s} 0 R >> >>")), s)
        };
        let other = {
            let data = swf(false, recipe.seed ^ 0x77, 40);
            let s = pdf.stream("<< /Type /EmbeddedFile /Subtype /application#2Fx-shockwave-flash >>", &data);
            pdf.dict(&format!("<< /Type /Filespec /F (other.swf) /UF (other.swf) /EF << /F {s} 0 R >> >>"))
        };
        let source = if recipe.wrapper == 2 { "other.swf" } else { c.name() };
        let params = format!(" /Params << /Type /RichMediaParams /FlashVars (source={source}&autoPlay=true&loop=true) >>");
        let inst = pdf.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {swf_fs} 0 R{params} >>"));
        let config = pdf.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Name (Main) /Instances [{inst} 0 R] >>"));
        let content = pdf.dict(&format!(
            "<< /Assets << /Names [({}) {fs} 0 R (VPlayer.swf) {swf_fs} 0 R (other.swf) {other} 0 R] >> /Configurations [{config} 0 R] >>",
            c.name()
        ));
        let settings = pdf.dict(&format!("<< /Type /RichMediaSettings /Activation << /Condition /XA /Configuration {config} 0 R >> >>"));
        vec![annot(&mut pdf, recipe, format!(" /Subtype /RichMedia /T (Rich clip) /RichMediaContent {content} 0 R /RichMediaSettings {settings} 0 R"))]
    };
    let page = pdf.next();
    let refs: Vec<String> = annots.iter().flat_map(|a| if recipe.duplicate { vec![format!("{a} 0 R"), format!("{a} 0 R")] } else { vec![format!("{a} 0 R")] }).collect();
    pdf.dict(&format!("<< /Type /Page /Parent {} 0 R /MediaBox [0 0 {} {}] /Rotate {} /Annots [{}] >>", page + 1, PAGE.0, PAGE.1, recipe.rotation as i32 * 90, refs.join(" ")));
    let pages = pdf.next();
    pdf.dict(&format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let root = pdf.next();
    pdf.dict(&format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    (pdf.finish(root), root)
}

fn item(origin: &'static str, kind: &'static str, recipe: &Recipe, title: &str) -> Item {
    let rotation = recipe.rotation % 4;
    let hidden = recipe.flags() & 2 != 0 || recipe.flags() & 32 != 0;
    Item {
        origin: origin.into(),
        kind: kind.into(),
        rect: rotated_rect(RECT, PAGE, rotation).map(mm),
        title: Some(title.into()),
        hidden,
        poster: recipe.poster,
        window: "inline".into(),
        temp: "never".into(),
        playable: kind == "video" || kind == "audio",
        filename: None,
        mime: None,
        source: "embedded".into(),
        wrapper: None,
        native: true,
        reason: None,
        volume: 1000,
        repeat: "1".into(),
        start: None,
        end: None,
        duration: None,
    }
}

/// What the authored recipe says the document holds.
pub fn expected(recipe: &Recipe) -> Got {
    let c = recipe.container();
    let kind = kind_name(c.kind());
    let mut got = Got::empty();
    match recipe.mechanism {
        4 => {
            let mut m = item("sound", "audio", recipe, "Sound clip");
            m.source = "sound".into();
            m.filename = None;
            m.mime = Some("audio/wav".into());
            got.items.push(m);
            let raw = recipe.sound_raw();
            let samples = samples(recipe.sound_params(), &raw);
            got.sound_len = Some(samples.len());
            got.sound_digest = Some(fnv(&samples.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>()));
            let wav = wav(recipe.sound_params(), &samples);
            got.wav_len = Some(wav.len());
            got.wav_digest = Some(fnv(&wav));
            got.zero_copy = false;
            got.open_error = None;
            got.spilled = true;
            got.spill_read_ok = true;
        }
        3 => {
            let k = if recipe.audio_only && kind != "unsupported" { "audio" } else { kind };
            let mut m = item("movie", k, recipe, "Movie clip");
            m.playable = k != "unsupported";
            m.filename = Some(c.name().into());
            m.mime = Some(c.mime().into());
            m.volume = 500;
            m.repeat = "forever".into();
            m.poster = recipe.poster;
            got.items.push(m);
            embedded_expected(&mut got, recipe, c, kind);
        }
        0 => {
            let mut m = item("screen", kind, recipe, "Screen clip");
            m.filename = Some(c.name().into());
            m.mime = Some(c.mime().into());
            m.window = recipe.window_name().into();
            m.volume = 800;
            m.repeat = "2".into();
            m.start = Some(0);
            m.duration = Some(2500);
            m.playable = matches!(c.kind(), MediaKind::Video | MediaKind::Audio);
            if !m.playable {
                m.source = "unsupported".into();
                m.mime = None;
                m.filename = None;
                m.reason = Some("no rendition is viable here".into());
                m.window = "inline".into();
                m.volume = 1000;
                m.repeat = "1".into();
                m.start = None;
                m.end = None;
                m.duration = None;
            }
            got.items.push(m);
            if matches!(c.kind(), MediaKind::Video | MediaKind::Audio) {
                embedded_expected(&mut got, recipe, c, kind);
            } else {
                got.open_error = Some("unsupported".into());
            }
        }
        1 => {
            let mut m = item("richmedia", kind, recipe, "Rich clip");
            m.filename = Some(c.name().into());
            m.mime = Some(c.mime().into());
            m.playable = matches!(c.kind(), MediaKind::Video | MediaKind::Audio);
            if !m.playable {
                m.source = "unsupported".into();
                m.filename = None;
                m.mime = None;
                m.reason = Some("the asset isn't a media container".into());
            }
            got.items.push(m);
            if matches!(c.kind(), MediaKind::Video | MediaKind::Audio) {
                embedded_expected(&mut got, recipe, c, kind);
            } else {
                got.open_error = Some("unsupported".into());
            }
        }
        _ => {
            // 0 vplayer allowlist, 1 generic player name, 2 a source naming another SWF.
            let wrapped = recipe.wrapper == 0;
            if wrapped {
                let mut m = item("richmedia", kind, recipe, "Rich clip");
                m.filename = Some(c.name().into());
                m.mime = Some(c.mime().into());
                m.wrapper = Some("vplayer.swf".into());
                m.native = false;
                m.playable = matches!(c.kind(), MediaKind::Video | MediaKind::Audio);
                if m.playable {
                    got.items.push(m);
                    embedded_expected(&mut got, recipe, c, kind);
                } else {
                    m.kind = "unsupported".into();
                    m.playable = false;
                    m.source = "unsupported".into();
                    m.filename = None;
                    m.mime = None;
                    m.wrapper = None;
                    m.native = false;
                    m.reason = Some("Flash content isn't supported".into());
                    got.items.push(m);
                    got.open_error = Some("unsupported".into());
                }
            } else {
                let mut m = item("richmedia", "unsupported", recipe, "Rich clip");
                m.source = "unsupported".into();
                m.playable = false;
                m.native = false;
                m.filename = None;
                m.mime = None;
                m.reason = Some("Flash content isn't supported".into());
                got.items.push(m);
                got.open_error = Some("unsupported".into());
            }
        }
    }
    if recipe.duplicate {
        let items = got.items.clone();
        got.items.extend(items);
    }
    got.has_markup = false;
    got.annots = 0;
    got.notes = 0;
    got
}

fn embedded_expected(got: &mut Got, recipe: &Recipe, c: Container, _kind: &str) {
    let data = recipe.payload();
    got.zero_copy = true;
    got.span_len = data.len() as u64;
    got.read_ok = true;
    got.spilled = true;
    got.spill_read_ok = true;
    got.spill_span_none = true;
    got.data_len = data.len();
    got.data_digest = fnv(&data);
    got.open_error = None;
    let _ = c;
}

// ---- the sample oracle (ISO 32000-1 §13.3, G.711) ----

fn samples(params: SoundParams, raw: &[u8]) -> Vec<i16> {
    let frame = params.frame_bytes();
    let frames = raw.len().div_ceil(frame);
    let mut out = Vec::with_capacity(frames * params.channels as usize);
    for f in 0..frames {
        let bytes = &raw[(f * frame).min(raw.len())..((f + 1) * frame).min(raw.len())];
        for c in 0..params.channels as usize {
            let at = c * (params.bits as usize / 8);
            if at + (params.bits as usize / 8) > bytes.len() {
                out.push(0);
                continue;
            }
            out.push(match (params.encoding, params.bits) {
                (SoundEncoding::Raw, 8) => ((bytes[at] as i16) - 128) << 8,
                (SoundEncoding::Signed, 8) => (bytes[at] as i8 as i16) << 8,
                (SoundEncoding::Raw, 16) => (u16::from_be_bytes([bytes[at], bytes[at + 1]]) as i32 - 32768) as i16,
                (SoundEncoding::Signed, 16) => i16::from_be_bytes([bytes[at], bytes[at + 1]]),
                (SoundEncoding::MuLaw, 8) => mulaw(bytes[at]),
                (SoundEncoding::ALaw, 8) => alaw(bytes[at]),
                _ => 0,
            });
        }
    }
    out
}

fn mulaw(b: u8) -> i16 {
    let u = !b as u32;
    let mut t = (((u & 0x0F) << 3) + 0x84) << ((u & 0x70) >> 4);
    t = t.saturating_sub(0x84);
    if u & 0x80 != 0 { -(t as i16) } else { t as i16 }
}

fn alaw(b: u8) -> i16 {
    let a = b ^ 0x55;
    let mut t = ((a & 0x0F) as u32) << 4;
    let seg = ((a & 0x70) >> 4) as u32;
    t += if seg == 0 { 8 } else { 0x108 };
    if seg > 1 {
        t <<= seg - 1;
    }
    if a & 0x80 != 0 { t as i16 } else { -(t as i16) }
}

fn wav(params: SoundParams, samples: &[i16]) -> Vec<u8> {
    let data = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(params.channels as u16).to_le_bytes());
    out.extend_from_slice(&params.rate.to_le_bytes());
    out.extend_from_slice(&((params.rate as usize * params.channels as usize * 2) as u32).to_le_bytes());
    out.extend_from_slice(&((params.channels as u16) * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

// ---- the host ----

pub struct Extract {
    dir: PathBuf,
    bug: Option<String>,
}

pub struct ExtractHost;

impl Host for ExtractHost {
    type App = Extract;
    type Action = Recipe;
    type Reply = Got;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Extract, Failure> {
        Ok(Extract { dir: common::trial_dir(ctx, "media-extract")?, bug: ctx.bug.clone() })
    }

    fn act(&self, app: &mut Extract, recipe: Recipe, _ctx: &HostCtx) -> Result<Got, Failure> {
        let (bytes, _root) = build(&recipe);
        let path = app.dir.join("probe.pdf");
        common::ok("write-fixture", std::fs::write(&path, &bytes))?;
        let doc = common::ok("open", Document::open(&path))?;
        let media = doc.media(0);
        let mut got = Got::empty();
        got.items = media.iter().map(item_of).collect();
        got.has_markup = doc.has_markup(0);
        got.annots = doc.annots(0).len();
        got.notes = reader_core::notes::markers(&doc, 0, 1.0, 0.0, Default::default()).len();

        if recipe.mechanism == 4 {
            let params = recipe.sound_params();
            let raw = recipe.sound_raw();
            let decoded = common::ok("sound-decode", decode_sound(params, &raw))?;
            let bytes: Vec<u8> = decoded.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            got.sound_len = Some(decoded.samples.len());
            got.sound_digest = Some(fnv(&bytes));
            match doc.open_page_media(0, 0, DocRights::default()) {
                Ok(stream) => {
                    let mut wav = Vec::new();
                    common::ok("media-write", stream.write_to(&mut wav))?;
                    got.wav_len = Some(wav.len());
                    got.wav_digest = Some(fnv(&wav));
                    got.wav_header_ok = wav.len() >= 44 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE" && &wav[36..40] == b"data" && u16::from_le_bytes([wav[20], wav[21]]) == 1;
                    got.zero_copy = stream.zero_copy();
                    got.spilled = stream.spilled();
                    got.span_len = stream.raw_pdf_span().map_or(0, |(_, len)| len);
                }
                Err(e) => got.open_error = Some(e.code().to_string()),
            }
        } else if !media.is_empty() {
            match doc.open_page_media(0, 0, DocRights::default()) {
                Ok(stream) => {
                    let mut all = vec![0u8; stream.len() as usize];
                    let n = stream.read_at(0, &mut all);
                    all.truncate(n);
                    got.read_ok = n == stream.len() as usize;
                    got.zero_copy = stream.zero_copy();
                    got.span_len = stream.raw_pdf_span().map_or(0, |(_, len)| len);
                    let mut out = Vec::new();
                    common::ok("media-write", stream.write_to(&mut out))?;
                    got.data_len = out.len();
                    got.data_digest = fnv(&out);
                    got.spilled = stream.spilled();
                }
                Err(e) => got.open_error = Some(e.code().to_string()),
            }
        }
        // Tier 3: a private spill file read back at every offset, whether or not this fixture
        // took that path.
        let data = if recipe.mechanism == 4 { recipe.sound_raw() } else { recipe.payload() };
        let meta = MediaMeta { mime: "application/octet-stream".into(), extension: "bin".into(), kind: MediaKind::Unsupported, size: data.len() as u64 };
        if let Ok(stream) = media::MediaStream::spill(&data, meta) {
            let mut all = vec![0u8; data.len()];
            let n = stream.read_at(0, &mut all);
            got.spilled = got.spilled || stream.spilled();
            got.spill_read_ok = n == data.len() && all == data;
            got.spill_span_none = stream.raw_pdf_span().is_none() && !stream.zero_copy();
            for at in [0usize, 1, data.len() / 2, data.len().saturating_sub(3)] {
                let mut buf = [0u8; 3];
                let want = &data[at..(at + 3).min(data.len())];
                let n = stream.read_at(at as u64, &mut buf);
                got.spill_read_ok &= n == want.len() && &buf[..n] == want;
            }
        } else {
            got.spill_read_ok = false;
        }

        match app.bug.as_deref() {
            Some("extract-truncates-stream") => {
                if got.data_len > 0 {
                    got.read_ok = false;
                    got.data_digest ^= 1;
                }
            }
            Some("extract-sound-raw-signed") if recipe.mechanism == 4 && recipe.sound % 6 == 2 => {
                let raw = recipe.sound_raw();
                let wrong: Vec<u8> = raw.as_chunks::<2>().0.iter().flat_map(|c| i16::from_be_bytes(*c).to_le_bytes()).collect();
                got.sound_digest = Some(fnv(&wrong));
            }
            Some("extract-dup-items") => {
                if let Some(first) = got.items.first().cloned() {
                    got.items.push(first);
                }
            }
            Some("extract-flashvars-flash") if recipe.mechanism == 2 => {
                if let Some(m) = got.items.first_mut() {
                    m.kind = "unsupported".into();
                    m.playable = false;
                    m.wrapper = None;
                    m.native = true;
                }
            }
            Some("extract-ignores-ef-priority") => {
                if got.items.first().is_some_and(|first| first.source == "embedded") {
                    got.data_digest ^= 0x8000_0000;
                }
            }
            _ => {}
        }
        Ok(got)
    }

    fn observe(&self, app: &Extract, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "dir": app.dir.to_string_lossy() }))
    }
}

fn recipe_gen() -> GenDesc {
    g::object([
        ("mechanism", g::int(0, 4)),
        ("container", g::int(0, 8)),
        ("wrapper", g::int(0, 2)),
        ("sound", g::int(0, 5)),
        ("channels", g::int(0, 1)),
        ("rate", g::int(0, RATES.len() as i64 - 1)),
        ("flags", g::int(0, FLAGS.len() as i64 - 1)),
        ("rotation", g::int(0, 3)),
        ("duplicate", g::boolean()),
        ("poster", g::boolean()),
        ("audio_only", g::boolean()),
        ("window", g::int(0, 3)),
        ("seed", g::int(1, 1_000_000)),
    ])
}

pub struct ExtractTest;

impl Test for ExtractTest {
    type State = ();
    type Action = Recipe;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "media_extract".into(),
            description: Some("Media annotations listed from real PDFs: Screen, RichMedia (native and wrapped), Movie and Sound, bytes, rotations, PCM and WAV".into()),
            max_steps: Some(4),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ExtractHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Recipe>> {
        let mut c = vec![Choice::generated("probe", recipe_gen()).weight(20)];
        // The hand-authored extremes: every mechanism, rotation and the sound matrix.
        for seed in 0..24u64 {
            let mechanism = [0, 1, 2, 3, 4][seed as usize % 5];
            let mut r = Recipe { mechanism, container: 0, wrapper: 0, sound: (seed % 6) as u8, channels: (seed % 2) as u8, rate: (seed % 4) as u8, flags: (seed % 7) as u8, rotation: (seed % 4) as u8, duplicate: seed % 3 == 0, poster: seed % 2 == 0, audio_only: seed % 4 == 0, window: (seed % 4) as u8, seed };
            r.container = (seed % 9) as u8;
            c.push(Choice::exact(r).weight(1));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Recipe) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let recipe: Recipe = sent.decode()?;
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let want = expected(&recipe);
        expect_eq!("media-extract/discovery", got.items.len(), want.items.len());
        expect_eq!("media-extract/metadata", got.items, want.items);
        expect_eq!("media-extract/classification", (got.has_markup, got.annots, got.notes), (false, 0, 0));
        expect_eq!("media-extract/bytes", (got.data_len, got.data_digest, got.read_ok), (want.data_len, want.data_digest, want.read_ok));
        expect_eq!("media-extract/sound-pcm", (got.sound_len, got.sound_digest), (want.sound_len, want.sound_digest));
        expect_eq!("media-extract/wav", (got.wav_len, got.wav_digest, got.wav_header_ok), (want.wav_len, want.wav_digest, true));
        expect_eq!("media-extract/zero-copy", (got.zero_copy, got.span_len), (want.zero_copy, want.span_len));
        expect_eq!("media-extract/spill", (got.spilled, got.spill_read_ok, got.spill_span_none), (true, true, true));
        expect_eq!("media-extract/open", got.open_error, want.open_error);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ExtractTest)]
}