//! Media end to end: the four mechanisms listed and opened from synthetic files, the zero-copy
//! byte range, the Sound codec's WAV, and the guards that keep active content out.

use reader_core::Document;
use reader_core::media::{self, DocRights, MediaByteSource, MediaKind, MediaOrigin, MediaRepeat, MediaSource, MediaWindow, Sniff, TempFile};
use reader_core::sound::{decode_sound, wav_bytes, SoundEncoding, SoundParams};

const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2avc1mp41";

struct Builder {
    objs: Vec<Vec<u8>>,
}

impl Builder {
    fn new() -> Self {
        Self { objs: Vec::new() }
    }
    fn next(&self) -> usize {
        self.objs.len() + 1
    }
    fn obj(&mut self, body: impl Into<Vec<u8>>) -> usize {
        self.objs.push(body.into());
        self.objs.len()
    }
    fn dict(&mut self, body: &str) -> usize {
        self.obj(body.as_bytes().to_vec())
    }
    fn stream(&mut self, dict: &str, data: &[u8]) -> usize {
        // Accept the dictionary with or without its own angle brackets.
        let inner = dict.trim();
        let inner = inner.strip_prefix("<<").and_then(|d| d.strip_suffix(">>")).unwrap_or(inner).trim();
        let mut b = format!("<< {inner} /Length {} >>\nstream\n", data.len()).into_bytes();
        b.extend_from_slice(data);
        b.extend_from_slice(b"\nendstream");
        self.obj(b)
    }
    /// Add a page with `annots`, its `/Pages` and its `/Catalog`; returns the catalog's number.
    fn page(&mut self, annots: &[usize]) -> usize {
        let page = self.objs.len() + 1;
        let pages = page + 1;
        let refs = annots.iter().map(|n| format!("{n} 0 R")).collect::<Vec<_>>().join(" ");
        self.dict(&format!("<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 600 800] /Annots [{refs}] >>"));
        self.dict(&format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
        self.dict(&format!("<< /Type /Catalog /Pages {pages} 0 R >>"))
    }
    fn finish(self, root: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend(format!("{} 0 obj\n", i + 1).bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \r\n", self.objs.len() + 1).bytes());
        for o in offs {
            out.extend(format!("{o:010} 00000 n \r\n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n", self.objs.len() + 1).bytes());
        out
    }
}

/// An embedded file stream and its FileSpec.
fn embedded(b: &mut Builder, name: &str, mime: &str, data: &[u8]) -> (usize, usize) {
    let stream = b.stream(&format!("<< /Type /EmbeddedFile /Subtype /{mime} /Params << /Size {} >> >>", data.len()), data);
    let fs = b.dict(&format!("<< /Type /Filespec /UF ({name}) /F ({name}) /EF << /F {stream} 0 R >> >>"));
    (fs, stream)
}

/// A `/Screen` with a rendition action. `/AN` names the annotation itself.
fn screen(b: &mut Builder, fs: usize, ct: &str, tf: Option<&str>) -> usize {
    let me = b.next();
    let tf = tf.map(|v| format!(" /P << /TF ({v}) >>")).unwrap_or_default();
    b.dict(&format!(
        "<< /Type /Annot /Subtype /Screen /Rect [50 50 250 200] /T (Intro) /Contents (media embedded by the writer) \
         /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT ({ct}){tf} >> >> >> >>"
    ))
}

fn doc_of(b: Builder, root: usize) -> Document {
    Document::from_bytes(b.finish(root), None).unwrap()
}

fn screen_doc(bytes: &[u8], ct: &str) -> Document {
    let mut b = Builder::new();
    let (fs, _) = embedded(&mut b, "clip.mp4", "video#2Fmp4", bytes);
    let a = screen(&mut b, fs, ct, None);
    let root = b.page(&[a]);
    doc_of(b, root)
}

/// The viewer reads a page's annotations for its notes before it asks about media; the
/// annotation list leaves media out, and answering from it hid every clip on the page.
#[test]
fn media_is_found_after_the_annotations_were_read() {
    let doc = screen_doc(MP4, "video/mp4");
    assert!(doc.annots(0).iter().all(|a| !a.is_media()));
    assert!(doc.has_media_on_page(0));
}

#[test]
fn screen_rendition_is_listed_and_streams_zero_copy() {
    let doc = screen_doc(MP4, "video/mp4");
    assert!(doc.has_media_on_page(0));
    let list = doc.media(0);
    assert_eq!(list.len(), 1);
    let m = &list[0];
    assert_eq!(m.origin, MediaOrigin::Screen);
    assert_eq!(m.kind, MediaKind::Video);
    assert_eq!(m.title.as_deref(), Some("Intro"));
    assert_eq!(m.rect, [50.0, 600.0, 250.0, 750.0]);
    match &m.source {
        MediaSource::Embedded { filename, mime, .. } => {
            assert_eq!(filename.as_deref(), Some("clip.mp4"));
            assert_eq!(mime.as_deref(), Some("video/mp4"));
        }
        other => panic!("not embedded: {other:?}"),
    }
    // A poster's /Contents is not a comment: it pollutes neither notes nor markup.
    assert!(doc.annots(0).is_empty());
    assert!(reader_core::notes::markers(&doc, 0, 1.0, 0.0, Default::default()).is_empty());
    assert!(!doc.has_markup(0));

    let stream = doc.open_page_media(0, 0, DocRights::default()).unwrap();
    assert!(stream.zero_copy(), "unfiltered and unencrypted: no copy");
    let (offset, len) = stream.raw_pdf_span().expect("a window into the file");
    assert_eq!(len, MP4.len() as u64);
    let file = doc.engine_pdf().unwrap();
    assert_eq!(&file.data().as_ref()[offset as usize..(offset + len) as usize], MP4);
    let mut at = [0u8; 4];
    assert_eq!(stream.read_at(4, &mut at), 4);
    assert_eq!(&at, b"ftyp");
    assert_eq!(doc.permissions(), None);

    // A bare Screen takes the rendition a Link over it carries: the Link's /AN names the Screen.
    let mut b = Builder::new();
    let (fs, mp4) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let target = b.next();
    b.dict("<< /Type /Annot /Subtype /Screen /Rect [50 50 250 200] >>");
    let link = b.dict(&format!(
        "<< /Type /Annot /Subtype /Link /Rect [50 50 250 200] /A << /S /Rendition /OP 0 /AN {target} 0 R /R << /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >> >> >>"
    ));
    let root = b.page(&[target, link]);
    let doc = doc_of(b, root);
    let list = doc.media(0);
    assert_eq!(list.len(), 1, "the Link itself is not media");
    assert_eq!(list[0].kind, MediaKind::Video);
    assert_eq!(list[0].source.obj().unwrap().num, mp4 as u32);
}

#[test]
fn richmedia_native_wrapper_3d_and_flash() {
    // Native: a Video configuration whose instance is the MP4.
    let mut b = Builder::new();
    let (fs, mp4) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let inst = b.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs} 0 R >>"));
    let cfg = b.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Instances [{inst} 0 R] >>"));
    let content = b.dict(&format!("<< /Type /RichMediaContent /Configurations [{cfg} 0 R] >>"));
    let settings = b.dict(
        "<< /Activation << /Presentation << /Style /Windowed /Window << /Width 320 /Height 240 >> /Toolbar << /Play true >> >> >> >>",
    );
    let a = b.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [40 60 300 240] /T (Native) /RichMediaContent {content} 0 R /RichMediaSettings {settings} 0 R /AP << /N << /Type /XObject /Subtype /Form /BBox [0 0 1 1] >> >> >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.origin, MediaOrigin::RichMedia);
    assert_eq!(m.kind, MediaKind::Video);
    assert!(m.playable());
    assert_eq!(m.source.obj().unwrap().num, mp4 as u32);
    // The instance that plays is known, and /RichMediaSettings makes it a 320x240 window with
    // the player's controls.
    assert_eq!(m.instance.unwrap().num, inst as u32);
    assert_eq!(m.window, MediaWindow::Floating { width: 320.0, height: 240.0, title: None });
    assert!(m.play.show_controls);

    // media9: VPlayer.swf plus FlashVars naming the MP4 next to it.
    let mut b = Builder::new();
    let swf = b.stream("<< /Type /EmbeddedFile >>", b"CWS\x10\x00\x00\x00not-inflated");
    let (fs_mp4, mp4) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let fs_swf = b.dict(&format!("<< /Type /Filespec /UF (VPlayer.swf) /F (VPlayer.swf) /EF << /F {swf} 0 R >> >>"));
    let assets = b.dict(&format!("<< /Names [(VPlayer.swf) {fs_swf} 0 R (clip.mp4) {fs_mp4} 0 R] >>"));
    let inst = b.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs_swf} 0 R /Params << /FlashVars (source=clip.mp4&autoPlay=true) >> >>"));
    let cfg = b.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Instances [{inst} 0 R] >>"));
    let content = b.dict(&format!("<< /Type /RichMediaContent /Assets {assets} 0 R /Configurations [{cfg} 0 R] >>"));
    let a = b.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [40 60 300 240] /RichMediaContent {content} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::Video, "the wrapper is unwrapped to the clip");
    assert_eq!(m.source.obj().unwrap().num, mp4 as u32, "never the SWF");
    assert!(m.playable());

    // 3D: the hard gate stops at the configuration's subtype.
    let mut b = Builder::new();
    let u3d = b.stream("<< /Type /EmbeddedFile /Subtype /model#2Fu3d >>", b"U3D\x00\x00");
    let fs = b.dict(&format!("<< /Type /Filespec /UF (scene.u3d) /F (scene.u3d) /EF << /F {u3d} 0 R >> >>"));
    let inst = b.dict(&format!("<< /Type /RichMediaInstance /Subtype /3D /Asset {fs} 0 R >>"));
    let cfg = b.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /3D /Instances [{inst} 0 R] >>"));
    let content = b.dict(&format!("<< /Type /RichMediaContent /Configurations [{cfg} 0 R] >>"));
    let a = b.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [40 60 300 240] /RichMediaContent {content} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::ThreeD);
    assert!(!m.playable());
    assert!(doc.open_page_media(0, 0, DocRights::default()).is_err());

    // A plain SWF with no allowlisted source is reported, never played.
    let mut b = Builder::new();
    let swf = b.stream("<< /Type /EmbeddedFile >>", b"FWS\x0anot-a-player");
    let fs = b.dict(&format!("<< /Type /Filespec /UF (evil.swf) /F (evil.swf) /EF << /F {swf} 0 R >> >>"));
    let inst = b.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs} 0 R >>"));
    let cfg = b.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Instances [{inst} 0 R] >>"));
    let content = b.dict(&format!("<< /Type /RichMediaContent /Configurations [{cfg} 0 R] >>"));
    let a = b.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [40 60 300 240] /RichMediaContent {content} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::Unsupported);
    assert!(m.reason.as_deref().is_some_and(|r| r.contains("Flash")));
}

#[test]
fn richmedia_flashvars_traversal_is_refused() {
    let mut b = Builder::new();
    let swf = b.stream("<< /Type /EmbeddedFile >>", b"CWS\x10\x00\x00\x00x");
    let (fs_mp4, _) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let fs_swf = b.dict(&format!("<< /Type /Filespec /UF (VPlayer.swf) /F (VPlayer.swf) /EF << /F {swf} 0 R >> >>"));
    let assets = b.dict(&format!("<< /Names [(VPlayer.swf) {fs_swf} 0 R (clip.mp4) {fs_mp4} 0 R] >>"));
    let inst = b.dict(&format!("<< /Type /RichMediaInstance /Subtype /Video /Asset {fs_swf} 0 R /Params << /FlashVars (source=../../secret.mp4) >> >>"));
    let cfg = b.dict(&format!("<< /Type /RichMediaConfiguration /Subtype /Video /Instances [{inst} 0 R] >>"));
    let content = b.dict(&format!("<< /Type /RichMediaContent /Assets {assets} 0 R /Configurations [{cfg} 0 R] >>"));
    let a = b.dict(&format!("<< /Type /Annot /Subtype /RichMedia /Rect [40 60 300 240] /RichMediaContent {content} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    assert_eq!(doc.media(0)[0].kind, MediaKind::Unsupported);
}

#[test]
fn movie_embedded_and_external_path() {
    let mut b = Builder::new();
    let (fs, _) = embedded(&mut b, "film.mp4", "video#2Fmp4", MP4);
    let mv = b.dict(&format!("<< /Type /Movie /F {fs} 0 R /Aspect [320 240] /A << /Volume 0.5 /ShowControls true /Mode /Repeat /Rate 24 >> >>"));
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Movie /Rect [10 10 110 90] /T (Film) /Movie {mv} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::Video);
    assert!(m.playable());
    // The Movie Activation dictionary's /Volume, /ShowControls, /Mode and /Rate.
    assert_eq!(m.play.volume, 0.5);
    assert!(m.play.show_controls);
    assert_eq!(m.play.repeat, MediaRepeat::Forever);
    assert_eq!(m.play.rate, 24.0);

    let mut b = Builder::new();
    let mv = b.dict("<< /Type /Movie /F << /Type /Filespec /F (..\\\\..\\\\secret.mp4) /UF (..\\\\..\\\\secret.mp4) >> /Aspect [320 240] >>");
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Movie /Rect [10 10 110 90] /Movie {mv} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert!(matches!(m.source, MediaSource::ExternalFile { .. }));
    assert!(!m.playable());
    assert!(doc.open_page_media(0, 0, DocRights::default()).is_err(), "a path the file names is never opened");
}

#[test]
fn sound_encodings_and_wav_from_a_document() {
    let cases: [(&str, u8, &[u8]); 4] = [
        ("Raw", 8, &[0x00, 0x80, 0xFF]),
        ("Signed", 8, &[0x80, 0x00, 0x7F]),
        ("Raw", 16, &[0x00, 0x00, 0x80, 0x00]),
        ("Signed", 16, &[0x80, 0x00, 0x7F, 0xFF]),
    ];
    let wanted: [&[i16]; 4] = [&[-32768, 0, 32512], &[-32768, 0, 32512], &[-32768, 0], &[-32768, 32767]];
    let mut b = Builder::new();
    let mut annots = Vec::new();
    for ((enc, bits, data), want) in cases.iter().zip(wanted) {
        let s = b.stream(&format!("<< /Type /Sound /R 8000 /C 1 /B {bits} /E /{enc} >>"), data);
        annots.push(b.dict(&format!("<< /Type /Annot /Subtype /Sound /Rect [10 10 30 30] /Sound {s} 0 R /Name /Speaker >>")));
        let decoded = decode_sound(SoundParams { rate: 8000, channels: 1, bits: *bits, encoding: match *enc { "Raw" => SoundEncoding::Raw, "Signed" => SoundEncoding::Signed, "muLaw" => SoundEncoding::MuLaw, _ => SoundEncoding::ALaw } }, data).unwrap();
        assert_eq!(decoded.samples, want);
    }
    let root = b.page(&annots);
    let doc = doc_of(b, root);
    let list = doc.media(0);
    assert_eq!(list.len(), 4);
    for (i, want) in wanted.iter().enumerate() {
        assert_eq!(list[i].kind, MediaKind::Audio);
        let wav = doc.open_page_media(0, i, DocRights::default()).unwrap();
        let bytes = wav.as_slice().unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 1, "WAVE_FORMAT_PCM");
        assert_eq!(u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]), 8000);
        assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 16);
        let n = u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]) as usize;
        assert_eq!(n, want.len() * 2);
        let got: Vec<i16> = bytes[44..44 + n].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(got, *want);
    }
}

#[test]
fn g711_tables_and_padded_frames() {
    assert_eq!(reader_core::sound::MULAW[0x00], -32124);
    assert_eq!(reader_core::sound::MULAW[0x80], 32124);
    assert_eq!(reader_core::sound::MULAW[0x7F], 0);
    assert_eq!(reader_core::sound::MULAW[0xFF], 0);
    assert_eq!(reader_core::sound::ALAW[0xAA], 32256);
    assert_eq!(reader_core::sound::ALAW[0x2A], -32256);
    assert_eq!(reader_core::sound::ALAW[0xD5], 8);
    assert_eq!(reader_core::sound::ALAW[0x55], -8);
    // A trailing partial stereo frame keeps its complete sample and zero-pads the rest.
    let d = decode_sound(SoundParams { rate: 8000, channels: 2, bits: 8, encoding: SoundEncoding::Signed }, &[1, 2, 3]).unwrap();
    assert_eq!(d.samples, vec![256, 512, 768, 0]);
    assert_eq!(d.padded_samples, 1);
    assert_eq!(wav_bytes(&d).unwrap().len(), 44 + 8);
    // Out of range is refused, not clamped.
    assert!(decode_sound(SoundParams { rate: 7999, channels: 1, bits: 8, encoding: SoundEncoding::Raw }, &[0]).is_err());
    assert!(decode_sound(SoundParams { rate: 8000, channels: 1, bits: 12, encoding: SoundEncoding::Raw }, &[0]).is_err());
    assert!(decode_sound(SoundParams { rate: 8000, channels: 1, bits: 16, encoding: SoundEncoding::MuLaw }, &[0, 1]).is_err());
}

#[test]
fn sixteen_bit_padding_is_below_one_frame() {
    // A trailing odd byte is not a complete sample, so it never adds a frame's worth of padding.
    let mono = decode_sound(SoundParams { rate: 8000, channels: 1, bits: 16, encoding: SoundEncoding::Signed }, &[0x00, 0x01, 0x02]).unwrap();
    assert_eq!(mono.samples, vec![1]);
    assert_eq!(mono.padded_samples, 0);
    // Five complete samples across two channels: two whole frames, the last frame short one
    // sample, so exactly one zero is padded.
    let stereo = decode_sound(SoundParams { rate: 8000, channels: 2, bits: 16, encoding: SoundEncoding::Signed }, &[0, 1, 0, 2, 0, 3, 0, 4, 0, 5]).unwrap();
    assert_eq!(stereo.samples, vec![1, 2, 3, 4, 5, 0]);
    assert_eq!(stereo.padded_samples, 1);
}

#[test]
fn selector_prefers_the_embedded_clip_and_cycles_terminate() {
    // A remote MR first, an embedded MP4 second: the embedded one is chosen.
    let mut b = Builder::new();
    let (fs, mp4) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let url_fs = b.dict("<< /Type /Filespec /FS /URL /F (https://example.com/clip.mp4) >>");
    let remote = b.dict(&format!("<< /S /MR /C << /S /MCD /D {url_fs} 0 R /CT (video/mp4) >> >>"));
    let local = b.dict(&format!("<< /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >>"));
    let sel = b.dict(&format!("<< /S /SR /R [{remote} 0 R {local} 0 R] >>"));
    let me = b.next();
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 100 100] /A << /S /Rendition /OP 0 /AN {me} 0 R /R {sel} 0 R >> >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::Video);
    assert_eq!(m.source.obj().unwrap().num, mp4 as u32);

    // A selector that lists itself: no viable child, no hang.
    let mut b = Builder::new();
    let sel = b.next();
    let inner = b.dict(&format!("<< /S /SR /R [{sel} 0 R] >>"));
    assert_eq!(inner, sel);
    let me = b.next();
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 100 100] /A << /S /Rendition /OP 0 /AN {me} 0 R /R {sel} 0 R >> >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    assert_eq!(doc.media(0)[0].kind, MediaKind::Unsupported);

    // A clip section whose /D is itself: refused, no hang.
    let mut b = Builder::new();
    let mcs = b.next();
    let sec = b.dict(&format!("<< /S /MCS /D {mcs} 0 R >>"));
    assert_eq!(sec, mcs);
    let me = b.next();
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 100 100] /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C {sec} 0 R >> >> >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    assert_eq!(doc.media(0)[0].kind, MediaKind::Unsupported);

    // A /Next chain that points back at itself: walked once, then stops.
    let mut b = Builder::new();
    let (fs, _) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let mr = b.dict(&format!("<< /S /MR /C << /S /MCD /D {fs} 0 R /CT (video/mp4) >> >>"));
    let act = b.next();
    let me = act + 1;
    let action = b.dict(&format!("<< /S /Rendition /OP 0 /AN {me} 0 R /R {mr} 0 R /Next {act} 0 R >>"));
    assert_eq!(action, act);
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 100 100] /A {act} 0 R >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    assert_eq!(doc.media(0)[0].kind, MediaKind::Video);
}

#[test]
fn clip_sections_fold_their_offsets() {
    // MCD at 0; an inner section starting at 1.5 and ending at 5; an outer one adding 2 more
    // seconds to the start and asking for 10 to the end (clamped to the inner end).
    let mut b = Builder::new();
    let (fs, _) = embedded(&mut b, "clip.mp4", "video#2Fmp4", MP4);
    let mcd = b.dict(&format!("<< /S /MCD /D {fs} 0 R /CT (video/mp4) >>"));
    let inner = b.dict(&format!(
        "<< /S /MCS /D {mcd} 0 R /MH << /B << /S /T /T << /S /S /V 1.5 >> >> >> /BE << /E << /S /T /T 5 >> >> >>"
    ));
    let outer = b.dict(&format!("<< /S /MCS /D {inner} 0 R /BE << /B << /S /T /T 2 >> /E << /S /T /T 10 >> >> >>"));
    let me = b.next();
    let a = b.dict(&format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 100 100] /A << /S /Rendition /OP 0 /AN {me} 0 R /R << /S /MR /C {outer} 0 R >> >> >>"));
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let m = &doc.media(0)[0];
    assert_eq!(m.kind, MediaKind::Video);
    assert_eq!(m.play.start_sec, Some(3.5));
    assert_eq!(m.play.end_sec, Some(5.0));
}

#[test]
fn magic_denylist_and_mime_spoof_are_refused() {
    assert!(matches!(media::sniff(b"FWS\x0a"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"CWS\x0a"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"ZWS\x0a"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"<!doctype html><html>"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"<?xml version=\"1.0\"?>"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"%PDF-1.7"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"PK\x03\x04"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"MZ\x90\x00"), Sniff::Denied(_)));
    assert!(matches!(media::sniff(b"\x7fELF"), Sniff::Denied(_)));
    assert!(media::mime_is_denied("text/html"));
    assert!(media::mime_is_denied("image/svg+xml"));
    assert!(matches!(media::sniff(MP4), Sniff::Media(f) if f.kind == MediaKind::Video));

    // HTML bytes declared as video/mp4: the bytes win, and the clip isn't playable or opened.
    let doc = screen_doc(b"<!doctype html><html><body>hi</body></html>", "video/mp4");
    let m = &doc.media(0)[0];
    assert!(!m.playable());
    assert_eq!(m.kind, MediaKind::Unsupported);
    assert!(doc.open_page_media(0, 0, DocRights::default()).is_err());
}

/// A spilling stream is the third tier: a private file, written once and read back at offsets.
/// A write-only descriptor (the bug this guards) answers every read with EBADF, so the stream
/// looked empty.
#[test]
fn a_spill_file_reads_back_at_every_offset() {
    let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let meta = media::MediaMeta { mime: "audio/wav".into(), extension: "wav".into(), kind: MediaKind::Audio, size: bytes.len() as u64 };
    let stream = media::MediaStream::spill(&bytes, meta).unwrap();
    assert!(stream.spilled());
    assert!(!stream.zero_copy());
    assert_eq!(stream.len(), bytes.len() as u64);
    assert!(stream.as_slice().is_none(), "a spill file is never in memory");
    let mut all = vec![0u8; bytes.len()];
    assert_eq!(stream.read_at(0, &mut all), bytes.len());
    assert_eq!(all, bytes);
    for offset in [0usize, 1, 7, 500, bytes.len() - 3] {
        let want = &bytes[offset..(offset + 3).min(bytes.len())];
        let mut buf = [0u8; 3];
        let n = stream.read_at(offset as u64, &mut buf);
        assert_eq!(n, want.len(), "read at {offset}");
        assert_eq!(&buf[..n], want, "bytes at {offset}");
    }
    let mut buf = [0u8; 4];
    assert_eq!(stream.read_at(bytes.len() as u64, &mut buf), 0, "past the end");
}

/// A file starting with ASCII 'G' is not MPEG-TS: a 64-byte sample used to call any such text
/// `video/mp2t`. Three sync bytes 188 apart are the proof.
#[test]
fn a_leading_g_is_not_mpeg_ts() {
    assert_eq!(media::sniff(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"), Sniff::Unknown);
    assert_eq!(media::sniff(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"), Sniff::Unknown);
    let mut ts = vec![0u8; 377];
    for at in [0, 188, 376] {
        ts[at] = 0x47;
    }
    assert!(matches!(media::sniff(&ts), Sniff::Media(f) if f.mime == "video/mp2t"));
    assert_eq!(media::sniff(&ts[..376]), Sniff::Unknown, "two sync bytes aren't three");
}

#[test]
fn temp_file_policy_is_fail_closed() {
    let unencrypted = DocRights::default();
    let encrypted_no_bits = DocRights { encrypted: true, owner: false, permissions: None };
    let encrypted_copy = DocRights { encrypted: true, owner: false, permissions: Some(16) };
    assert!(!TempFile::Never.allows_temp_file(unencrypted), "TEMPNEVER is never");
    assert!(!TempFile::Extract.allows_temp_file(encrypted_no_bits), "no /P bits: fail closed");
    assert!(TempFile::Extract.allows_temp_file(encrypted_copy));
    assert!(TempFile::Extract.allows_temp_file(unencrypted));
    assert!(TempFile::Always.allows_temp_file(encrypted_no_bits));
    assert_eq!(media::safe_file_name(Some("../../etc/passwd"), None, "media"), "passwd.bin");
    assert_eq!(media::safe_file_name(Some("CON"), None, "media"), "_CON.bin");
}

#[test]
fn safe_file_name_stays_within_120_bytes_and_hides_device_extensions() {
    // The cap counts bytes: 40 emoji are 160 bytes before the extension, and a cut cannot split
    // one, so the stem loses whole characters rather than overflowing.
    let long = media::safe_file_name(Some(&"\u{1F600}".repeat(40)), None, "media");
    assert!(long.len() <= 120, "{} bytes: {long:?}", long.len());
    assert!(long.ends_with(".bin"), "{long:?}");
    // Windows reserves the name before the first dot for every extension spelling.
    assert_eq!(media::safe_file_name(Some("CON.foo.bar"), None, "media"), "_CON.foo.bar");
    assert_eq!(media::safe_file_name(Some("nul.txt.gz"), None, "media"), "_nul.txt.gz");
    // Windows ignores trailing spaces in the base name, so the device hides behind them too.
    assert_eq!(media::safe_file_name(Some("CON .foo.bar"), None, "media"), "_CON .foo.bar");
    assert_eq!(media::safe_file_name(Some("COM1.a.b"), None, "media"), "_COM1.a.b");
    assert_eq!(media::safe_file_name(Some("lpt9.x.y"), None, "media"), "_lpt9.x.y");
    // A prefixed device name still fits the cap.
    let device = media::safe_file_name(Some(&format!("con.{}.txt", "\u{1F600}".repeat(40))), None, "media");
    assert!(device.len() <= 120, "{} bytes: {device:?}", device.len());
    assert!(device.starts_with("_con."), "{device:?}");
}

// ---- A Flate bomb past the in-memory cap, refused when spilling isn't allowed ----

struct Bits {
    out: Vec<u8>,
    n: u8,
}

impl Bits {
    fn new() -> Self {
        Self { out: Vec::new(), n: 0 }
    }
    fn push(&mut self, bit: u32) {
        if self.n == 0 {
            self.out.push(0);
        }
        if bit & 1 == 1 {
            *self.out.last_mut().unwrap() |= 1 << self.n;
        }
        self.n = (self.n + 1) % 8;
    }
    fn field(&mut self, v: u32, n: u8) {
        for i in 0..n {
            self.push((v >> i) & 1);
        }
    }
    fn code(&mut self, code: u32, n: u8) {
        for i in (0..n).rev() {
            self.push((code >> i) & 1);
        }
    }
}

/// A zlib stream of an MP4 header then `n - header` zero bytes: literals, then 258-byte
/// matches at distance 1. The header keeps the decoded clip recognisably media, so the test
/// reaches the size cap rather than the container check.
fn deflate_zeros(n: usize) -> Vec<u8> {
    const HEAD: &[u8] = b"\x00\x00\x00\x18ftypisom";
    let body = n - HEAD.len();
    let mut w = Bits::new();
    w.field(1, 1); // BFINAL
    w.field(1, 2); // fixed Huffman
    for &b in HEAD {
        w.code(0x30 + b as u32, 8);
    }
    w.code(0x30, 8); // the first zero
    let matches = (body - 1) / 258;
    let rest = (body - 1) % 258;
    for _ in 0..matches {
        w.code(0xC5, 8); // length code 285 = 258 bytes
        w.code(0, 5); // distance 1
    }
    for _ in 0..rest {
        w.code(0x30, 8); // literal 0
    }
    w.code(0, 7); // end of block
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&w.out);
    // Adler-32 over the header and the zeros; zero bytes leave s1 unchanged.
    let mut s1 = 1u64;
    let mut s2 = 0u64;
    for &b in HEAD {
        s1 = (s1 + b as u64) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    s2 = (s2 + (body as u64 % 65_521) * s1) % 65_521;
    out.extend_from_slice(&(((s2 as u32) << 16) | s1 as u32).to_be_bytes());
    out
}

#[test]
fn a_flate_bomb_past_the_cap_is_refused_without_a_temp_file() {
    let n = media::IN_MEMORY_CAP + 1;
    let packed = deflate_zeros(n);
    let mut b = Builder::new();
    let stream = b.stream("<< /Type /EmbeddedFile /Subtype /video#2Fmp4 /Filter /FlateDecode >>", &packed);
    let fs = b.dict(&format!("<< /Type /Filespec /UF (clip.mp4) /F (clip.mp4) /EF << /F {stream} 0 R >> >>"));
    let a = screen(&mut b, fs, "video/mp4", None);
    let root = b.page(&[a]);
    let doc = doc_of(b, root);
    let err = doc.open_page_media(0, 0, DocRights::default()).unwrap_err();
    assert_eq!(err.kind, reader_core::ErrorKind::Unsupported);
    assert!(err.message.contains("temporary"), "{}", err.message);
}