//! Property and fuzz suites for the media and binary codecs: the ISO 32000 `/Sound` PCM to WAV
//! encoder, the magic-byte sniffer and temp-file namer, Reduce File Size, and the `hayro-syntax`
//! stream/xref parser.
//!
//! The generators build invalid sound parameters, 16-bit partial frames, active-content
//! polyglots, hostile file names, PDFs with mutated xrefs and filter bombs. Every property is a
//! safety or round-trip contract; a failure here is a finding, not a flake.

use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro_syntax::Pdf;
use hayro_syntax::object::{Object, ObjectIdentifier};
use reader_core::Document;
use reader_core::media::{self, MediaFormat, MediaKind, Sniff};
use reader_core::sound::{DecodedSound, SoundEncoding, SoundParams, decode_sound, wav_bytes, write_wav};
use reader_core::CancelToken;
use reader_ops::Bytes;
use reader_ops::edit::EditDoc;
use reader_ops::edit::compress::{Level, parse_target_size, reduce_to_bytes};
use std::io::Write;
use std::sync::{Arc, OnceLock};
use tear_pbt::prelude::*;
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::{property, regenerate};

// ---------------------------------------------------------------------------------------------
// PDF construction
// ---------------------------------------------------------------------------------------------

/// A PDF from explicit object numbers, with an xref for every slot (gaps are free entries).
fn build_pdf(entries: &[(u32, Vec<u8>)], root: u32) -> Vec<u8> {
    let max = entries.iter().map(|(n, _)| *n).max().unwrap_or(1).max(root);
    let size = max as usize + 1;
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets: Vec<Option<usize>> = vec![None; size];
    for (num, body) in entries {
        offsets[*num as usize] = Some(out.len());
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets[1..] {
        match offset {
            Some(offset) => out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root {root} 0 R >>\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    out
}

fn dict(d: impl Into<String>) -> Vec<u8> {
    d.into().into_bytes()
}

fn simple_objects(pages: usize, widths: &[u32], heights: &[u32], with_image: bool) -> Vec<(u32, Vec<u8>)> {
    let pages = pages.max(1);
    let image_obj = if with_image { Some(3 + 2 * pages as u32) } else { None };
    let kids = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ");
    let mut objects = vec![
        (1, dict("<< /Type /Catalog /Pages 2 0 R >>")),
        (2, dict(format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>"))),
    ];
    for i in 0..pages {
        let width = *widths.get(i).unwrap_or(&400);
        let height = *heights.get(i).unwrap_or(&500);
        let xobject = image_obj.map(|obj| format!(" /XObject << /Im0 {obj} 0 R >>")).unwrap_or_default();
        objects.push((
            3 + i as u32,
            dict(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources <<{xobject} >> /Contents {} 0 R >>",
                3 + pages as u32 + i as u32
            )),
        ));
    }
    for i in 0..pages {
        let mut content = format!("q 1 0 0 1 20 20 cm BT /F1 12 Tf (Page {i}) Tj ET Q").into_bytes();
        if with_image {
            content.extend_from_slice(b" q 40 0 0 40 20 40 cm /Im0 Do Q");
        }
        let body = [
            format!("<< /Length {} >>\nstream\n", content.len()).into_bytes(),
            content,
            b"\nendstream".to_vec(),
        ]
        .concat();
        objects.push((3 + pages as u32 + i as u32, body));
    }
    if let Some(image_obj) = image_obj {
        let (width, height) = (80usize, 80usize);
        let mut pixels = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                pixels.push(((x * 7 + y * 13) % 251) as u8);
                pixels.push(((x * 17 + y * 5) % 241) as u8);
                pixels.push(((x * 3 + y * 29) % 239) as u8);
            }
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&pixels).expect("compress the image");
        let compressed = encoder.finish().expect("finish the image");
        let body = [
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
                compressed.len()
            )
            .into_bytes(),
            compressed,
            b"\nendstream".to_vec(),
        ]
        .concat();
        objects.push((image_obj, body));
    }
    objects
}

// ---------------------------------------------------------------------------------------------
// /Sound PCM to WAV
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SoundCase {
    params: SoundParams,
    raw: Vec<u8>,
}

/// A valid 16-bit stream ending one byte past a frame boundary: the last frame has no complete
/// 16-bit sample, so the decoder pads a whole frame.
fn truncated_16_bit_case() -> Gen<SoundCase> {
    pbt_gen::tuple((
        pbt_gen::one_of(vec![pbt_gen::constant(1u8), pbt_gen::u8_range(1..=8)]),
        pbt_gen::constant_from(vec![SoundEncoding::Raw, SoundEncoding::Signed]),
        pbt_gen::usize_range(0..=48),
    ))
    .map(|(channels, encoding, frames)| {
        let frame = 2 * usize::from(channels);
        SoundCase {
            params: SoundParams { rate: 8000, channels, bits: 16, encoding },
            raw: vec![0x5a; frame * frames + 1],
        }
    })
}

impl Arbitrary for SoundCase {
    fn arbitrary() -> Gen<Self> {
        let general = pbt_gen::tuple((
            pbt_gen::one_of(vec![
                pbt_gen::u32_range(8000..=192_000),
                pbt_gen::u32_range(8000..=192_000),
                pbt_gen::u32_range(0..=u32::MAX),
                pbt_gen::constant_from(vec![0, 1, 7999, 192_001, u32::MAX]),
            ]),
            pbt_gen::one_of(vec![
                pbt_gen::constant(1u8),
                pbt_gen::u8_range(1..=8),
                pbt_gen::u8_range(0..=12),
            ]),
            pbt_gen::constant_from(vec![8u8, 16, 8, 16, 12, 0, 24, 7, 32]),
            pbt_gen::constant_from(vec![SoundEncoding::Raw, SoundEncoding::Signed, SoundEncoding::MuLaw, SoundEncoding::ALaw]),
            pbt_gen::one_of(vec![
                pbt_gen::bytes_len(0..=256),
                pbt_gen::usize_range(0..=64).map(|frames| vec![0x5a; frames * 2 + 1]),
            ]),
        ))
        .map(|(rate, channels, bits, encoding, raw)| SoundCase { params: SoundParams { rate, channels, bits, encoding }, raw });
        pbt_gen::one_of(vec![general, truncated_16_bit_case()])
    }
}

fn params_valid(params: SoundParams) -> bool {
    (8000..=192_000).contains(&params.rate)
        && (1..=8).contains(&params.channels)
        && matches!(params.bits, 8 | 16)
        && !(matches!(params.encoding, SoundEncoding::MuLaw | SoundEncoding::ALaw) && params.bits != 8)
}

#[tear_pbt::test(runs = 400)]
fn sound_decoder_refuses_invalid_parameters(cx: &mut PropCx, case: SoundCase) {
    let valid = params_valid(case.params);
    cx.collect(if valid { "valid" } else { "invalid" });
    cx.target(case.raw.len() as f64, "raw-bytes");
    let frame = case.params.frame_bytes().max(1);
    let decoded = decode_sound(case.params, &case.raw);
    if !valid {
        prop_assert!(decoded.is_err(), "invalid parameters were accepted: {:?}", case.params);
        return;
    }
    if case.raw.len() < frame {
        prop_assert!(decoded.is_err(), "a stream shorter than one frame was decoded");
        return;
    }
    let sound = decoded.expect("a valid, frame-long stream decodes");
    prop_assert_eq!(sound.samples.len() % usize::from(sound.channels), 0, "samples are frame-aligned");
    prop_assert!(sound.padded_samples <= usize::from(sound.channels));
    // A trailing odd byte of a 16-bit stream is not a sample: only the complete samples and
    // the zero-fill of their partial frame are present.
    let complete_samples = match case.params.bits {
        8 => case.raw.len(),
        _ => case.raw.len() / 2,
    };
    prop_assert_eq!(
        sound.samples.len(),
        complete_samples.div_ceil(usize::from(case.params.channels)) * usize::from(case.params.channels),
        "every complete sample is present and only the last frame is padded"
    );
    let decoded_from_bytes = match case.params.bits {
        8 => case.raw.len(),
        _ => case.raw.len() / 2,
    };
    prop_assert_eq!(sound.padded_samples, sound.samples.len() - decoded_from_bytes, "padding is exactly the samples added");
    prop_assert!(sound.frames() > 0);
    prop_assert!(sound.seconds().is_finite() && sound.seconds() >= 0.0);
}

/// The decoder's contract is that it zero-fills just the channels the last frame is missing, so
/// `padded_samples` is below one frame. A 16-bit stream ending in a half sample used to pad a
/// whole frame instead, which this property exists to catch.
#[tear_pbt::test(runs = 400)]
fn sound_padding_is_less_than_one_frame(cx: &mut PropCx, case: SoundCase) {
    if !params_valid(case.params) {
        return;
    }
    cx.target(case.raw.len() as f64, "raw-bytes");
    let frame = case.params.frame_bytes();
    if case.raw.len() < frame {
        return;
    }
    let sound = decode_sound(case.params, &case.raw).expect("a valid, frame-long stream decodes");
    prop_assert!(
        sound.padded_samples < usize::from(sound.channels),
        "padded {} samples for {} channels ({} raw bytes, {} bits, {:?})",
        sound.padded_samples,
        sound.channels,
        case.raw.len(),
        case.params.bits,
        case.params.encoding
    );
}

#[derive(Clone, Debug)]
struct WavCase {
    sound: DecodedSound,
}

impl Arbitrary for WavCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((
            pbt_gen::u8_range(0..=8),
            pbt_gen::u32_range(0..=500_000),
            pbt_gen::vec(pbt_gen::i16_range(i16::MIN..=i16::MAX), 0..=2048),
            pbt_gen::usize_range(0..=16),
        ))
        .map(|(channels, rate, samples, padded_samples)| WavCase { sound: DecodedSound { rate, channels, samples, padded_samples } })
    }
}

fn le_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

#[tear_pbt::test(runs = 300)]
fn sound_wav_encoder_matches_its_header(cx: &mut PropCx, case: WavCase) {
    let bytes = wav_bytes(&case.sound);
    if case.sound.channels == 0 {
        prop_assert!(bytes.is_err(), "a WAV needs at least one channel");
        return;
    }
    let bytes = bytes.expect("a WAV with a channel is written");
    let data_len = case.sound.samples.len() * 2;
    prop_assert_eq!(bytes.len(), 44 + data_len);
    prop_assert_eq!(&bytes[0..4], b"RIFF");
    prop_assert_eq!(&bytes[8..12], b"WAVE");
    prop_assert_eq!(&bytes[12..16], b"fmt ");
    prop_assert_eq!(le_u32(&bytes, 4) as usize, data_len + 36);
    prop_assert_eq!(le_u32(&bytes, 16), 16);
    prop_assert_eq!(le_u16(&bytes, 20), 1, "WAVE_FORMAT_PCM");
    prop_assert_eq!(usize::from(le_u16(&bytes, 22)), usize::from(case.sound.channels));
    prop_assert_eq!(le_u32(&bytes, 24), case.sound.rate);
    prop_assert_eq!(le_u32(&bytes, 28) as usize, case.sound.rate as usize * usize::from(case.sound.channels) * 2);
    prop_assert_eq!(usize::from(le_u16(&bytes, 32)), usize::from(case.sound.channels) * 2);
    prop_assert_eq!(le_u16(&bytes, 34), 16);
    prop_assert_eq!(&bytes[36..40], b"data");
    prop_assert_eq!(le_u32(&bytes, 40) as usize, data_len);

    let mut written = Vec::new();
    let n = write_wav(&case.sound, &mut written).expect("write_wav succeeds where wav_bytes does");
    prop_assert_eq!(n as usize, bytes.len());
    prop_assert_eq!(written, bytes, "write_wav and wav_bytes agree byte for byte");
    cx.collect(if case.sound.samples.is_empty() { "empty" } else { "samples" });
}

// ---------------------------------------------------------------------------------------------
// Magic-byte sniffer
// ---------------------------------------------------------------------------------------------

const ACTIVE_PREFIXES: [&[u8]; 20] = [
    b"FWS",
    b"CWS",
    b"ZWS",
    b"<html>",
    b"<?xml",
    b"<svg",
    b"<!DOCTYPE",
    b"<",
    b"%PDF-",
    b"PK\x03\x04",
    b"PK\x05\x06",
    b"MZ",
    b"\x7fELF",
    &[0xFE, 0xED, 0xFA, 0xCE],
    &[0xCE, 0xFA, 0xED, 0xFE],
    &[0xFE, 0xED, 0xFA, 0xCF],
    &[0xCF, 0xFA, 0xED, 0xFE],
    &[0xCA, 0xFE, 0xBA, 0xBE],
    &[0xBE, 0xBA, 0xFE, 0xCA],
    &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
];

const MEDIA_TAILS: [&[u8]; 5] = [
    b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom",
    b"RIFF\x24\x00\x00\x00WAVEfmt ",
    b"ID3\x04\x00\x00\x00\x00\x00\x00",
    b"OggS\x00\x02",
    b"\x1a\x45\xdf\xa3",
];

#[derive(Clone, Debug)]
struct ActiveCase {
    bytes: Vec<u8>,
    must_deny: bool,
}

fn active_case_gen() -> Gen<ActiveCase> {
    let signature = pbt_gen::constant_from(ACTIVE_PREFIXES.iter().map(|s| s.to_vec()).collect::<Vec<_>>());
    let whitespace = pbt_gen::string_of(pbt_gen::constant_from(vec![' ', '\t', '\r', '\n', '\x0c']), 0..=20);
    let suffix = pbt_gen::one_of(vec![
        pbt_gen::bytes_len(0..=64),
        pbt_gen::constant_from(MEDIA_TAILS.iter().map(|t| t.to_vec()).collect::<Vec<_>>()),
    ]);
    pbt_gen::tuple((signature, pbt_gen::bool(), whitespace, suffix)).map(|(signature, bom, whitespace, suffix)| {
        let mut bytes = Vec::new();
        if bom {
            bytes.extend_from_slice(b"\xEF\xBB\xBF");
        }
        bytes.extend_from_slice(whitespace.as_bytes());
        bytes.extend_from_slice(&signature);
        bytes.extend_from_slice(&suffix);
        ActiveCase { bytes, must_deny: true }
    })
}

impl Arbitrary for ActiveCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::one_of(vec![
            active_case_gen(),
            pbt_gen::bytes_len(0..=4096).map(|bytes| ActiveCase { bytes, must_deny: false }),
        ])
    }
}

#[tear_pbt::test(runs = 500)]
fn media_sniff_never_lets_active_content_through(cx: &mut PropCx, case: ActiveCase) {
    let sniffed = media::sniff(&case.bytes);
    if case.must_deny {
        prop_assert!(matches!(sniffed, Sniff::Denied(_)), "active content was sniffed as {sniffed:?}: {:?}", case.bytes);
    }
    cx.collect(match sniffed {
        Sniff::Media(_) => "media",
        Sniff::Denied(_) => "denied",
        Sniff::Unknown => "unknown",
    });
    cx.target(case.bytes.len() as f64, "bytes");
}

// ---------------------------------------------------------------------------------------------
// safe_file_name
// ---------------------------------------------------------------------------------------------

const DEVICES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4",
    "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn media_format(format: &str) -> MediaFormat {
    match format {
        "wav" => MediaFormat { mime: "audio/wav", extension: "wav", kind: MediaKind::Audio },
        "mp4" => MediaFormat { mime: "video/mp4", extension: "mp4", kind: MediaKind::Video },
        "mp3" => MediaFormat { mime: "audio/mpeg", extension: "mp3", kind: MediaKind::Audio },
        "flac" => MediaFormat { mime: "audio/flac", extension: "flac", kind: MediaKind::Audio },
        _ => MediaFormat { mime: "video/webm", extension: "webm", kind: MediaKind::Video },
    }
}

fn format_gen() -> Gen<Option<MediaFormat>> {
    pbt_gen::one_of(vec![
        pbt_gen::constant(None),
        pbt_gen::constant_from(vec!["wav", "mp4", "mp3", "flac", "webm"]).map(|name| Some(media_format(name))),
    ])
}

#[derive(Clone, Debug)]
struct NameCase {
    declared: Option<String>,
    format: Option<MediaFormat>,
}

impl Arbitrary for NameCase {
    fn arbitrary() -> Gen<Self> {
        let declared = pbt_gen::one_of(vec![
            pbt_gen::constant(None),
            pbt_gen::string().max_len(300).map(Some),
            pbt_gen::string_of(pbt_gen::char_range('\u{0400}'..='\u{04ff}'), 40..=220).map(Some),
            pbt_gen::string_of(pbt_gen::char_range('\u{1F600}'..='\u{1F64F}'), 20..=120).map(Some),
            pbt_gen::constant_from(vec![
                "../../etc/passwd".to_string(),
                "C:\\Windows\\CON.txt".to_string(),
                "\\\\server\\share\\nul.pdf".to_string(),
                "con".to_string(),
                "NUL.txt".to_string(),
                "COM1.foo.bar".to_string(),
                "..".to_string(),
                ".".to_string(),
                String::new(),
                "a\0b.pdf".to_string(),
                "a\u{202e}b.pdf".to_string(),
                "  .pdf  ".to_string(),
                "<>:\"|?*\\/x".to_string(),
                "folder/".to_string(),
                "\\".to_string(),
                "\u{85}\u{9b}".to_string(),
            ])
            .map(Some),
        ]);
        pbt_gen::tuple((declared, format_gen())).map(|(declared, format)| NameCase { declared, format })
    }
}

#[tear_pbt::test(runs = 400)]
fn safe_file_name_is_a_safe_basename(cx: &mut PropCx, case: NameCase) {
    let name = media::safe_file_name(case.declared.as_deref(), case.format, "media");
    cx.target(name.len() as f64, "name-bytes");
    prop_assert!(!name.is_empty(), "safe_file_name returned an empty name");
    prop_assert!(name != "." && name != "..", "safe_file_name returned {name:?}");
    prop_assert!(!name.contains('/') && !name.contains('\\'), "safe_file_name returned a path separator: {name:?}");
    prop_assert!(!name.chars().any(char::is_control), "safe_file_name returned a control character: {name:?}");
    prop_assert!(!name.contains('\0'));
    let (stem, extension) = name.rsplit_once('.').expect("a name always has an extension");
    prop_assert!(!stem.is_empty() && !extension.is_empty(), "safe_file_name returned {name:?}");
    prop_assert!(!DEVICES.contains(&stem.to_ascii_lowercase().as_str()), "bare device name: {name:?}");
    if let Some(format) = case.format {
        prop_assert_eq!(extension, format.extension, "the sniffed format's extension wins");
    }
}

// The cap counts bytes, not characters, so a stem of emoji is shortened at a character
// boundary and the appended extension still fits.
#[tear_pbt::test(runs = 200)]
fn safe_file_name_fits_the_120_byte_limit(cx: &mut PropCx, case: NameCase) {
    let name = media::safe_file_name(case.declared.as_deref(), case.format, "media");
    cx.target(name.len() as f64, "name-bytes");
    prop_assert!(name.len() <= 120, "safe_file_name returned {} bytes: {name:?}", name.len());
}

/// Windows reserves a device name for every extension spelling: `CON`, `CON.txt` and
/// `CON.foo.bar` all name the console. `safe_file_name` must neutralise all of them.
#[derive(Clone, Debug)]
struct DeviceCase(String);

impl Arbitrary for DeviceCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::constant_from(vec![
            "CON.foo.bar".to_string(),
            "nul.txt.gz".to_string(),
            "COM1.a.b".to_string(),
            "lpt9.x.y".to_string(),
            "aux.one.two".to_string(),
            "prn.data.bak".to_string(),
        ])
        .map(DeviceCase)
    }
}

// Windows reserves the segment before the first dot, so "CON.foo.bar" must be neutralised too.
#[tear_pbt::test(runs = 100)]
fn safe_file_name_neutralises_every_device_extension(cx: &mut PropCx, case: DeviceCase) {
    let name = media::safe_file_name(Some(&case.0), None, "media");
    let first = name.split('.').next().unwrap_or(&name);
    cx.collect(&name);
    prop_assert!(!DEVICES.contains(&first.to_ascii_lowercase().as_str()), "a Windows device name survived: {name:?} from {:?}", case.0);
}

// ---------------------------------------------------------------------------------------------
// Reduce File Size
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ReduceCase {
    widths: Vec<u32>,
    heights: Vec<u32>,
    with_image: bool,
    level: Level,
}

fn level_gen() -> Gen<Level> {
    pbt_gen::one_of(vec![
        pbt_gen::constant(Level::Lossless),
        pbt_gen::constant(Level::Balanced),
        pbt_gen::constant(Level::Smallest),
        pbt_gen::tuple((pbt_gen::f32_range(50.0..=300.0), pbt_gen::u8_range(1..=100)))
            .map(|(max_dpi, quality)| Level::Custom { max_dpi, quality }),
    ])
}

impl Arbitrary for ReduceCase {
    fn arbitrary() -> Gen<Self> {
        let page = pbt_gen::tuple((pbt_gen::u32_range(100..=600), pbt_gen::u32_range(100..=800)));
        pbt_gen::tuple((pbt_gen::vec(page, 1..=5), pbt_gen::bool(), level_gen())).map(|(pages, with_image, level)| {
            let (widths, heights): (Vec<u32>, Vec<u32>) = pages.into_iter().unzip();
            ReduceCase { widths, heights, with_image, level }
        })
    }
}

fn edit_doc(bytes: Vec<u8>) -> EditDoc {
    reader_ops::edit::open(Arc::new(Bytes::Owned(bytes)), None, None).expect("the generated document opens for editing")
}

#[tear_pbt::test(runs = 120)]
fn reduce_reopens_with_every_page(cx: &mut PropCx, case: ReduceCase) {
    let pages = case.widths.len();
    let source = build_pdf(&simple_objects(pages, &case.widths, &case.heights, case.with_image), 1);
    let doc = edit_doc(source);
    prop_assert_eq!(doc.page_count(), pages);

    let (written, reduced) = reduce_to_bytes(&doc, case.level, &CancelToken::new()).expect("a valid document reduces");
    prop_assert!(reduced.after > 0);
    let reopened = Document::from_bytes(written, None).expect("the reduced copy reopens");
    prop_assert_eq!(reopened.page_count(), pages, "the reduced copy keeps every page");
    prop_assert!(!reopened.is_encrypted());
    cx.collect(&format!("level:{}", case.level.name()));
    cx.collect(if case.with_image { "with-image" } else { "text-only" });
    cx.target(pages as f64, "pages");
}

fn special_f32() -> Gen<f32> {
    pbt_gen::one_of(vec![
        pbt_gen::f32(),
        pbt_gen::constant(f32::NAN),
        pbt_gen::constant(f32::INFINITY),
        pbt_gen::constant(f32::NEG_INFINITY),
        pbt_gen::constant(-0.0),
        pbt_gen::constant(0.0),
        pbt_gen::constant(-1.0),
        pbt_gen::constant(f32::MAX),
    ])
}

#[derive(Clone, Debug)]
struct WildLevelCase {
    max_dpi: f32,
    quality: u8,
    with_image: bool,
}

impl Arbitrary for WildLevelCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((special_f32(), pbt_gen::u8_range(0..=255), pbt_gen::bool()))
            .map(|(max_dpi, quality, with_image)| WildLevelCase { max_dpi, quality, with_image })
    }
}

/// `Level::Custom` is a public value with no validation documented. Whatever a caller builds,
/// `reduce_to_bytes` must not panic: it either produces a copy with the same pages or a clean
/// error.
#[tear_pbt::test(runs = 100)]
fn reduce_with_arbitrary_custom_level_never_panics(cx: &mut PropCx, case: WildLevelCase) {
    let source = build_pdf(&simple_objects(2, &[200, 320], &[300, 480], case.with_image), 1);
    let doc = edit_doc(source);
    let level = Level::Custom { max_dpi: case.max_dpi, quality: case.quality };
    match reduce_to_bytes(&doc, level, &CancelToken::new()) {
        Ok((bytes, _)) => {
            let reopened = Document::from_bytes(bytes, None).expect("an accepted custom level writes a readable copy");
            prop_assert_eq!(reopened.page_count(), 2);
            cx.collect("ok");
        }
        Err(_) => cx.collect("refused"),
    }
}

#[derive(Clone, Debug)]
struct SizeInput(String);

impl Arbitrary for SizeInput {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::one_of(vec![
            pbt_gen::string().max_len(40),
            pbt_gen::constant_from(vec![
                "0".to_string(),
                "0.0".to_string(),
                "0.4".to_string(),
                "1".to_string(),
                "1K".to_string(),
                "1.5MB".to_string(),
                "2MiB".to_string(),
                "3 GiB".to_string(),
                ".5M".to_string(),
                "1e5".to_string(),
                "999999999999999999999999999999".to_string(),
                "18446744073709551616".to_string(),
                "NaN".to_string(),
                "inf".to_string(),
                "-1M".to_string(),
                "1.2.3M".to_string(),
                "\u{85}".to_string(),
            ]),
        ])
        .map(SizeInput)
    }
}

#[tear_pbt::test(runs = 300)]
fn parse_target_size_never_returns_zero(cx: &mut PropCx, case: SizeInput) {
    match parse_target_size(&case.0) {
        Ok(bytes) => prop_assert!(bytes > 0, "accepted {:?} as zero bytes", case.0),
        Err(message) => {
            prop_assert!(!message.is_empty());
            cx.collect("refused");
        }
    }
    cx.target(case.0.len() as f64, "chars");
}

// ---------------------------------------------------------------------------------------------
// hayro-syntax: arbitrary and crafted bytes
// ---------------------------------------------------------------------------------------------

/// Open `bytes` and decode every stream the parser exposes, under the same decoded-length cap a
/// renderer uses. Panics and multi-hundred-megabyte allocations are what this guards against.
fn probe_pdf(cx: &mut PropCx, bytes: Vec<u8>) {
    cx.target(bytes.len() as f64, "bytes");
    if let Ok(pdf) = Pdf::new(bytes) {
        cx.collect("opened");
        let pages = pdf.pages().len();
        prop_assert!(pages <= 1 << 30);
        for object in pdf.objects() {
            if let Object::Stream(stream) = object {
                let decoded = hayro_syntax::with_max_decoded_len(256 * 1024, || stream.decoded());
                if let Ok(data) = decoded {
                    prop_assert!(data.len() <= 256 * 1024, "a stream decoded past the cap: {} bytes", data.len());
                    cx.collect("stream-ok");
                } else {
                    cx.collect("stream-error");
                }
            }
        }
    }
}

#[tear_pbt::test(runs = 300)]
fn hayro_syntax_arbitrary_bytes_never_panic(cx: &mut PropCx, bytes: Vec<u8>) {
    probe_pdf(cx, bytes);
}

fn base_pdf() -> &'static Vec<u8> {
    static BASE: OnceLock<Vec<u8>> = OnceLock::new();
    BASE.get_or_init(|| {
        build_pdf(
            &simple_objects(2, &[300, 420], &[400, 500], true),
            1,
        )
    })
}

#[derive(Clone, Debug)]
struct Mutated(Vec<u8>);

impl Arbitrary for Mutated {
    fn arbitrary() -> Gen<Self> {
        let base = base_pdf();
        let mutation = pbt_gen::tuple((pbt_gen::usize_range(0..=base.len() - 1), pbt_gen::u8_range(0..=255)));
        pbt_gen::vec(mutation, 1..=8).map(move |mutations| {
            let mut bytes = base.clone();
            for (at, value) in mutations {
                bytes[at] = value;
            }
            Mutated(bytes)
        })
    }
}

#[tear_pbt::test(runs = 300)]
fn hayro_syntax_mutated_xrefs_and_headers_never_panic(cx: &mut PropCx, case: Mutated) {
    probe_pdf(cx, case.0);
}

const FILTER_NAMES: [&str; 10] = [
    "FlateDecode",
    "ASCIIHexDecode",
    "ASCII85Decode",
    "LZWDecode",
    "RunLengthDecode",
    "Fl",
    "AHx",
    "LZW",
    "UnknownFilter",
    "Crypt",
];

#[derive(Clone, Copy, Debug)]
struct PredictorParams {
    predictor: i32,
    colors: u8,
    columns: u8,
    bits: u8,
}

#[derive(Clone, Debug)]
struct FilterCase {
    filters: Vec<&'static str>,
    scalar: bool,
    data: Vec<u8>,
    params: Option<PredictorParams>,
}

fn predictor_gen() -> Gen<PredictorParams> {
    pbt_gen::tuple((
        pbt_gen::constant_from(vec![-1i32, 0, 1, 2, 10, 11, 12, 13, 14, 15, 16, 255]),
        pbt_gen::u8_range(1..=8),
        pbt_gen::u8_range(1..=16),
        pbt_gen::constant_from(vec![1u8, 2, 4, 8, 16]),
    ))
    .map(|(predictor, colors, columns, bits)| PredictorParams { predictor, colors, columns, bits })
}

fn filter_case_gen() -> Gen<FilterCase> {
    let filters = pbt_gen::vec(pbt_gen::constant_from(FILTER_NAMES.to_vec()), 0..=8);
    let data = pbt_gen::bytes_len(0..=512);
    let params = pbt_gen::option(predictor_gen());
    pbt_gen::tuple((filters, data, params)).map(|(filters, data, params)| FilterCase {
        scalar: filters.len() == 1,
        filters,
        data,
        params,
    })
}

fn valid_flate_case_gen() -> Gen<FilterCase> {
    pbt_gen::tuple((pbt_gen::bytes_len(0..=512), pbt_gen::option(predictor_gen()))).map(|(data, params)| {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&data).expect("compress the stream");
        FilterCase { filters: vec!["FlateDecode"], scalar: true, data: encoder.finish().expect("finish the stream"), params }
    })
}

impl Arbitrary for FilterCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::one_of(vec![filter_case_gen(), valid_flate_case_gen()])
    }
}

fn filter_pdf(case: &FilterCase) -> Vec<u8> {
    let filter = match case.filters.len() {
        0 => String::new(),
        1 if case.scalar => format!(" /Filter /{}", case.filters[0]),
        _ => format!(" /Filter [{}]", case.filters.iter().map(|f| format!("/{f}")).collect::<Vec<_>>().join(" ")),
    };
    let params = match case.params {
        None => String::new(),
        Some(p) => {
            let one = format!("<< /Predictor {} /Colors {} /Columns {} /BitsPerComponent {} >>", p.predictor, p.colors, p.columns, p.bits);
            if case.filters.len() > 1 {
                format!(" /DecodeParms [{}]", vec![one; case.filters.len()].join(" "))
            } else {
                format!(" /DecodeParms {one}")
            }
        }
    };
    let body = [
        format!("<< /Length {}{filter}{params} >>\nstream\n", case.data.len()).into_bytes(),
        case.data.clone(),
        b"\nendstream".to_vec(),
    ]
    .concat();
    let mut objects = simple_objects(1, &[200], &[200], false);
    objects.retain(|(number, _)| *number != 4);
    objects.push((4, body));
    build_pdf(&objects, 1)
}

#[tear_pbt::test(runs = 500)]
fn hayro_syntax_crafted_filter_chains_never_panic(cx: &mut PropCx, case: FilterCase) {
    cx.target(case.filters.len() as f64, "filters");
    cx.target(case.data.len() as f64, "bytes");
    let bytes = filter_pdf(&case);
    let pdf = Pdf::new(bytes).expect("the generated stream document opens");
    let stream = pdf.xref().get::<hayro_syntax::object::Stream<'_>>(ObjectIdentifier::new(4, 0)).expect("object 4 is a stream");
    let decoded = hayro_syntax::with_max_decoded_len(256 * 1024, || stream.decoded());
    match decoded {
        Ok(data) => prop_assert!(data.len() <= 256 * 1024, "decoded {} bytes past the cap", data.len()),
        Err(_) => cx.collect("error"),
    }
}

// ---------------------------------------------------------------------------------------------
// Shrinking proof
// ---------------------------------------------------------------------------------------------

#[test]
fn shrinking_produces_a_minimal_replayable_token() {
    let generator = pbt_gen::vec(pbt_gen::u8_range(0..=255), 0..=12);
    let failure = property(generator.clone(), |_cx, bytes: Vec<u8>| {
        prop_assert!(bytes.len() < 4, "planted failure: four bytes or more");
    })
    .seed(0x5EED_5EED)
    .runs(300)
    .failure_dir("none")
    .run()
    .expect_err("the planted property must fail");

    let token = failure.token.clone().expect("a failing trial has a tpbt1 token");
    assert!(token.starts_with("tpbt1_"), "unexpected replay token: {token}");
    assert!(failure.shrink_trials > 0 || failure.minimal_atoms <= failure.initial_atoms);

    let sample = regenerate(&generator, &token).expect("the token regenerates the failing case");
    assert_eq!(sample.len(), 4, "shrunk to the shortest failing vector: {sample:?}");
    assert!(sample.iter().all(|byte| *byte == 0), "shrunk every byte to zero: {sample:?}");

    let text = failure.minimal_counterexample.as_deref().unwrap_or("");
    assert!(text.contains("0, 0, 0, 0"), "minimal counterexample: {text:?}");
    assert!(failure.message.contains("planted failure"), "reason: {:?}", failure.message);
    assert!(failure.property_report.is_some());
}
