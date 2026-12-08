//! The media surface the apps use, driven headless: what a page's `/Screen`, `/RichMedia`,
//! `/Movie` and `/Sound` annotations carry, rendition selection under two platform profiles, the
//! playback lifecycle (the pure machine with a stand-in player), and hostile input.
//!
//! Each trial builds a real PDF from a drawn recipe, opens it with `reader-core` and checks what
//! a person or an app would see. Fixtures are synthetic and in-process; no decoder, file or
//! network is involved. A failure prints its shortest recipe and a replay token.

pub mod extract;
pub mod lifecycle;
pub mod rendition;
pub mod safety;

use serde::{Deserialize, Serialize};
use tear_host::g;
use tear_host::{ErasedTest, GenDesc};
use reader_core::media::MediaKind;

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    [extract::tests(), rendition::tests(), lifecycle::tests(), safety::tests()].into_iter().flatten().collect()
}

/// One object of a hand-built PDF. `Stream` keeps its bytes as bytes: a `/Sound` clip or a
/// deliberately hostile `/Length` can't go through a `String`.
pub enum Obj {
    Dict(Vec<u8>),
    Stream { dict: String, data: Vec<u8> },
}

/// A byte-level PDF builder: the catalog is whatever object the caller names, and the xref is
/// written correctly (the parser's real xref path is under test, not bypassed).
pub struct Pdf {
    objs: Vec<Obj>,
}

impl Default for Pdf {
    fn default() -> Self {
        Self::new()
    }
}

impl Pdf {
    pub fn new() -> Self {
        Self { objs: Vec::new() }
    }

    pub fn next(&self) -> usize {
        self.objs.len() + 1
    }

    pub fn dict(&mut self, body: impl Into<String>) -> usize {
        self.objs.push(Obj::Dict(body.into().into_bytes()));
        self.objs.len()
    }

    pub fn stream(&mut self, dict: &str, data: &[u8]) -> usize {
        self.stream_len(dict, data, data.len())
    }

    /// A stream whose `/Length` is `declared`, not the actual length (hostile input's shape).
    pub fn stream_len(&mut self, dict: &str, data: &[u8], declared: usize) -> usize {
        let inner = dict.trim();
        let inner = inner.strip_prefix("<<").and_then(|d| d.strip_suffix(">>")).unwrap_or(inner).trim();
        let dict = if inner.contains("/Length") { inner.to_string() } else { format!("{inner} /Length {declared}") };
        self.objs.push(Obj::Stream { dict, data: data.to_vec() });
        self.objs.len()
    }

    pub fn finish(&self, root: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, obj) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            match obj {
                Obj::Dict(body) => out.extend_from_slice(body),
                Obj::Stream { dict, data } => {
                    out.extend_from_slice(format!("<< {dict} >>\nstream\n").as_bytes());
                    out.extend_from_slice(data);
                    out.extend_from_slice(b"\nendstream");
                }
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \r\n", self.objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{x}\n%%EOF\n", self.objs.len() + 1).as_bytes());
        out
    }
}

/// A media container as the authored recipe names it. The bytes are a fixed, recognisable
/// header plus a seeded tail, so a recipe's expected MIME and kind are authored, not sniffed
/// again by the test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Container {
    Mp4,
    Mov,
    M4a,
    Mp3,
    Wav,
    Ogg,
    Webm,
    Flac,
    Unknown,
    Html,
    Svg,
    Pdf,
    Gif,
    Get,
}

impl Container {
    pub const ALL: [Container; 12] = [
        Self::Mp4,
        Self::Mov,
        Self::M4a,
        Self::Mp3,
        Self::Wav,
        Self::Ogg,
        Self::Webm,
        Self::Flac,
        Self::Unknown,
        Self::Html,
        Self::Svg,
        Self::Pdf,
    ];

    pub fn header(self) -> &'static [u8] {
        match self {
            Self::Mp4 => b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2avc1mp41",
            Self::Mov => b"\x00\x00\x00\x14ftypqt  \x00\x00\x02\x00qt  ",
            Self::M4a => b"\x00\x00\x00\x14ftypM4A \x00\x00\x02\x00M4A ",
            Self::Mp3 => b"ID3\x04\x00\x00\x00\x00\x00\x00",
            Self::Wav => b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00",
            Self::Ogg => b"OggS\x00\x02\x00\x00\x00\x00\x00\x00",
            Self::Webm => b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01\x42\xF7\x81\x01\x42\xF2\x81\x04",
            Self::Flac => b"fLaC\x00\x00\x00\x22",
            Self::Unknown => b"a clip whose container nothing recognises",
            Self::Html => b"<!doctype html><html><body>not media</body></html>",
            Self::Svg => b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            Self::Pdf => b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n",
            Self::Gif => b"GIF89a\x01\x00\x01\x00\x00\x00\x00;",
            Self::Get => b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Mp4 => "video/mp4",
            Self::Mov => "video/quicktime",
            Self::M4a => "audio/mp4",
            Self::Mp3 => "audio/mpeg",
            Self::Wav => "audio/wav",
            Self::Ogg => "audio/ogg",
            Self::Webm => "video/webm",
            Self::Flac => "audio/flac",
            Self::Unknown | Self::Html | Self::Svg | Self::Pdf | Self::Gif | Self::Get => "application/octet-stream",
        }
    }

    pub fn kind(self) -> MediaKind {
        match self {
            Self::Mp4 | Self::Mov | Self::Webm => MediaKind::Video,
            Self::M4a | Self::Mp3 | Self::Wav | Self::Ogg | Self::Flac => MediaKind::Audio,
            Self::Unknown | Self::Html | Self::Svg | Self::Pdf | Self::Gif | Self::Get => MediaKind::Unsupported,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Mp4 => "clip.mp4",
            Self::Mov => "clip.mov",
            Self::M4a => "clip.m4a",
            Self::Mp3 => "clip.mp3",
            Self::Wav => "clip.wav",
            Self::Ogg => "clip.ogg",
            Self::Webm => "clip.webm",
            Self::Flac => "clip.flac",
            Self::Unknown => "clip.bin",
            Self::Html => "clip.html",
            Self::Svg => "clip.svg",
            Self::Pdf => "clip.pdf",
            Self::Gif => "clip.gif",
            Self::Get => "clip.txt",
        }
    }

}

/// SplitMix64, for a payload tail that is reproducible from a seed.
pub fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A container's bytes for one recipe: its header and `len` seeded bytes (at least the header).
pub fn payload(container: Container, seed: u64, len: usize) -> Vec<u8> {
    let head = container.header();
    let mut out = head.to_vec();
    let mut state = seed | 1;
    while out.len() < len.max(head.len()) {
        out.extend_from_slice(&splitmix(&mut state).to_le_bytes());
    }
    out.truncate(len.max(head.len()));
    out
}

/// A SWF's opening bytes: a real one starts `FWS`/`CWS`/`ZWS`, never a container header.
pub fn swf(compressed: bool, seed: u64, len: usize) -> Vec<u8> {
    let mut out = if compressed { b"CWS\x0a".to_vec() } else { b"FWS\x0a".to_vec() };
    let mut state = seed | 1;
    while out.len() < len.max(4) {
        out.extend_from_slice(&splitmix(&mut state).to_le_bytes());
    }
    out.truncate(len.max(4));
    out
}

/// FNV-1a 64: an exact witness small enough for a reply.
pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The object shape of a `variant`: `{ "Variant": { field: ..., .. } }`.
pub fn variant(name: &str, fields: Vec<(&str, GenDesc)>) -> GenDesc {
    g::object([(name, g::object(fields))])
}

/// A page's rectangle for a media box rotated by `/Rotate` 0/90/180/270, in page space (y down).
/// The four corners are the recipe's authored point; the page's rotation is the authored
/// transform.
pub fn rotated_rect(rect: [f32; 4], page: (f32, f32), rotation: u8) -> [f32; 4] {
    let [x0, y0, x1, y1] = rect;
    let (w, h) = page;
    match rotation % 4 {
        1 => [y0, x0, y1, x1],
        2 => [w - x1, y0, w - x0, y1],
        3 => [h - y1, w - x1, h - y0, w - x0],
        _ => [x0, h - y1, x1, h - y0],
    }
}