//! The browser build's locale blobs: every language's table survives the round trip slot by
//! slot, and a corrupt one is refused rather than trusted (a cut download, a stale build).

use reader_i18n::{Language, decode_locale, encode_locale};

fn blob(slots: u32, ends: &[u32], text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"DLI1");
    out.extend_from_slice(&slots.to_le_bytes());
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    for end in ends {
        out.extend_from_slice(&end.to_le_bytes());
    }
    out.extend_from_slice(text);
    out
}

fn slots() -> usize {
    let valid = encode_locale(Language::from_tag("de").expect("German"));
    u32::from_le_bytes(valid[4..8].try_into().expect("a header")) as usize
}

#[test]
fn every_language_round_trips_every_slot() {
    let mut seen = 0;
    for lang in Language::all() {
        if lang == Language::ENGLISH {
            continue;
        }
        seen += 1;
        let encoded = encode_locale(lang);
        let (text, ends) = decode_locale(&encoded).unwrap_or_else(|e| panic!("{}: {e}", lang.tag()));
        lang.set();
        let mut start = 0;
        for (i, &end) in ends.iter().enumerate() {
            let end = end as usize;
            assert_eq!(&text[start..end], reader_i18n::text(i), "{}: slot {i}", lang.tag());
            start = end;
        }
        assert_eq!(start, text.len(), "{}: the last slot ends at the text's end", lang.tag());
    }
    // Every locale keeps the language-neutral "ocr" keyword (ASCII comma-separated) so typing OCR
    // in the command palette finds every text-recognition command in any language.
    for lang in Language::all() {
        lang.set();
        for kw in [reader_i18n::msg::KW_OCR_PAGE, reader_i18n::msg::KW_OCR_ALL, reader_i18n::msg::KW_OCR_SAVE] {
            assert!(kw.text().split(',').any(|k| k.trim().eq_ignore_ascii_case("ocr")), "{}: missing ocr alias in {:?}", lang.tag(), kw.text());
        }
    }
    Language::ENGLISH.set();
    assert!(seen >= 14, "the fourteen non-English languages are all here");
}

#[test]
fn a_corrupt_blob_is_refused() {
    let n = slots();
    let text = b"abc";
    let ends = vec![text.len() as u32; n];
    let good = blob(n as u32, &ends, text);
    assert!(decode_locale(&good).is_ok());

    let mut magic = good.clone();
    magic[0] = b'X';
    assert!(decode_locale(&magic).is_err(), "bad magic");
    assert!(decode_locale(&good[..good.len() - 1]).is_err(), "truncated");
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(decode_locale(&trailing).is_err(), "trailing bytes");
    assert!(decode_locale(&blob(n as u32 + 1, &vec![text.len() as u32; n + 1], text)).is_err(), "wrong number of slots");
    assert!(decode_locale(&blob(n as u32, &ends, &[0xff, b'a'])).is_err(), "not UTF-8");

    let mut backwards = good.clone();
    backwards[12..16].copy_from_slice(&3u32.to_le_bytes());
    backwards[16..20].copy_from_slice(&1u32.to_le_bytes());
    assert!(decode_locale(&backwards).is_err(), "ends going backwards");

    let mut past = good.clone();
    past[12..16].copy_from_slice(&4u32.to_le_bytes());
    assert!(decode_locale(&past).is_err(), "end past the text");

    // "aé": 0x61 then a two-byte é; an end after one byte of it splits the character.
    let split = blob(n as u32, &vec![2u32; n], &[0x61, 0xc3, 0xa9]);
    assert!(decode_locale(&split).is_err(), "end splitting a character");
}