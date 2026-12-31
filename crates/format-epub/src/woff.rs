//! Bounded WOFF 1 and WOFF 2 unpacking into plain SFNT font bytes.

use crate::budget::{CancelFn, Limits};
use crate::error::{Error, Result};
use brotli_decompressor::Decompressor;
use flate2::read::ZlibDecoder;
use rustc_hash::FxHashSet;
use std::io::Read;

const WOFF2_KNOWN_TAGS: [[u8; 4]; 63] = [
    *b"cmap", *b"head", *b"hhea", *b"hmtx", *b"maxp", *b"name", *b"OS/2", *b"post", *b"cvt ", *b"fpgm",
    *b"glyf", *b"loca", *b"prep", *b"CFF ", *b"VORG", *b"EBDT", *b"EBLC", *b"gasp", *b"hdmx", *b"kern",
    *b"LTSH", *b"PCLT", *b"VDMX", *b"vhea", *b"vmtx", *b"BASE", *b"GDEF", *b"GPOS", *b"GSUB", *b"EBSC",
    *b"JSTF", *b"MATH", *b"CBDT", *b"CBLC", *b"COLR", *b"CPAL", *b"SVG ", *b"sbix", *b"acnt", *b"avar",
    *b"bdat", *b"bloc", *b"bsln", *b"cvar", *b"fdsc", *b"feat", *b"fmtx", *b"fvar", *b"gvar", *b"hsty",
    *b"just", *b"lcar", *b"mort", *b"morx", *b"opbd", *b"prop", *b"trak", *b"Zapf", *b"Silf", *b"Glat",
    *b"Gloc", *b"Feat", *b"Sill",
];

fn check_cancel(cancel: Option<CancelFn<'_>>) -> Result<()> {
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn slice_at(data: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    let end = start.checked_add(len).ok_or_else(|| Error::invalid("font offset overflow"))?;
    data.get(start..end).ok_or_else(|| Error::invalid("truncated font data"))
}

fn read_u16(data: &[u8], off: usize) -> Result<u16> {
    let s = slice_at(data, off, 2)?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

fn read_i16(data: &[u8], off: usize) -> Result<i16> {
    let s = slice_at(data, off, 2)?;
    Ok(i16::from_be_bytes([s[0], s[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Result<u32> {
    let s = slice_at(data, off, 4)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn round4(n: u64) -> Option<u64> {
    n.checked_add(3).map(|v| v & !3)
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for c in chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 4];
        buf[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(buf));
    }
    sum
}

fn build_sfnt(
    flavor: u32,
    mut tables: Vec<([u8; 4], Vec<u8>)>,
    limits: &Limits,
    cancel: Option<CancelFn<'_>>,
) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    let n = tables.len();
    if n == 0 {
        return Err(Error::invalid("font has no tables"));
    }
    if n > usize::from(u16::MAX) {
        return Err(Error::limit("font has too many tables"));
    }
    tables.sort_by_key(|a| a.0);
    for pair in tables.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(Error::invalid("duplicate font table"));
        }
    }

    let header_len = 12u64
        .checked_add((n as u64).checked_mul(16).ok_or_else(|| Error::limit("font directory size overflow"))?)
        .ok_or_else(|| Error::limit("font directory size overflow"))?;
    let mut offsets = Vec::new();
    offsets.try_reserve_exact(n).map_err(|_| Error::limit("out of memory building font directory"))?;
    let mut pos = header_len;
    let mut head_offset = None;
    for (tag, data) in &mut tables {
        check_cancel(cancel)?;
        let is_head = *tag == *b"head";
        offsets.push(pos);
        if is_head && data.len() >= 12 {
            data[8..12].fill(0);
            head_offset = Some(pos);
        }
        let len = data.len() as u64;
        if len > u64::from(u32::MAX) {
            return Err(Error::limit("font table too large"));
        }
        let padded = round4(len).ok_or_else(|| Error::limit("font size overflow"))?;
        pos = pos.checked_add(padded).ok_or_else(|| Error::limit("font size overflow"))?;
        if pos > limits.max_font_bytes {
            return Err(Error::limit("font exceeds maximum size"));
        }
    }
    let total = pos;

    let mut checksums = Vec::new();
    checksums.try_reserve_exact(n).map_err(|_| Error::limit("out of memory building font checksums"))?;
    for (_, data) in &tables {
        checksums.push(table_checksum(data));
    }

    let total_usize = usize::try_from(total).map_err(|_| Error::limit("font too large"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total_usize).map_err(|_| Error::limit("out of memory building font"))?;

    let mut entry_selector = 0u16;
    let mut pow = 1usize;
    while pow.saturating_mul(2) <= n {
        pow *= 2;
        entry_selector += 1;
    }
    let search_range = (pow * 16) as u16;
    let range_shift = ((n - pow) * 16) as u16;
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for (((tag, data), off), csum) in tables.iter().zip(offsets.iter()).zip(checksums.iter()) {
        let off = u32::try_from(*off).map_err(|_| Error::limit("font offset too large"))?;
        let len = u32::try_from(data.len()).map_err(|_| Error::limit("font table too large"))?;
        out.extend_from_slice(tag);
        out.extend_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() & 3 != 0 {
            out.push(0);
        }
    }
    if out.len() as u64 != total {
        return Err(Error::invalid("font size calculation mismatch"));
    }
    if let Some(head_off) = head_offset {
        let sum = table_checksum(&out);
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(sum);
        let ho = usize::try_from(head_off).map_err(|_| Error::limit("font offset too large"))?;
        if ho.checked_add(12).is_some_and(|end| end <= out.len()) {
            out[ho + 8..ho + 12].copy_from_slice(&adjustment.to_be_bytes());
        }
    }
    Ok(out)
}

struct Woff1Entry {
    tag: [u8; 4],
    offset: usize,
    comp_len: usize,
    orig_len: u64,
}

fn decompress_zlib_table(src: &[u8], expected_len: usize, limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<Vec<u8>> {
    if expected_len as u64 > limits.max_font_bytes {
        return Err(Error::limit("font table exceeds maximum size"));
    }
    let mut decoder = ZlibDecoder::new(src);
    let mut out = Vec::new();
    out.try_reserve_exact(expected_len).map_err(|_| Error::limit("out of memory decompressing font table"))?;
    let mut buf = [0u8; 8 * 1024];
    while out.len() < expected_len {
        check_cancel(cancel)?;
        let remaining = expected_len - out.len();
        let want = remaining.min(buf.len());
        match decoder.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => return Err(Error::invalid("invalid compressed WOFF table")),
        }
    }
    if out.len() != expected_len {
        return Err(Error::invalid("WOFF table decompressed size mismatch"));
    }
    let mut extra = [0u8; 1];
    match decoder.read(&mut extra) {
        Ok(0) => Ok(out),
        Ok(_) => Err(Error::invalid("WOFF table decompressed larger than declared")),
        Err(_) => Err(Error::invalid("invalid compressed WOFF table trailer")),
    }
}

fn unpack_woff1(bytes: &[u8], limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<Vec<u8>> {
    if bytes.len() < 44 {
        return Err(Error::invalid("truncated WOFF header"));
    }
    let flavor = read_u32(bytes, 4)?;
    let declared_len = u64::from(read_u32(bytes, 8)?);
    let num_tables = usize::from(read_u16(bytes, 12)?);
    if read_u16(bytes, 14)? != 0 {
        return Err(Error::invalid("WOFF reserved field is nonzero"));
    }
    if num_tables == 0 {
        return Err(Error::invalid("WOFF has no tables"));
    }
    if num_tables > limits.max_font_tables {
        return Err(Error::limit("font has too many tables"));
    }
    let total_sfnt_size = u64::from(read_u32(bytes, 16)?);
    if total_sfnt_size > limits.max_font_bytes {
        return Err(Error::limit("font exceeds maximum size"));
    }
    if declared_len > bytes.len() as u64 {
        return Err(Error::invalid("truncated WOFF file"));
    }
    let directory_size = (num_tables as u64)
        .checked_mul(20)
        .and_then(|v| v.checked_add(44))
        .ok_or_else(|| Error::invalid("WOFF directory size overflow"))?;
    if directory_size > declared_len || directory_size > bytes.len() as u64 {
        return Err(Error::invalid("truncated WOFF directory"));
    }
    let mut expected_sfnt = 12u64
        .checked_add((num_tables as u64).checked_mul(16).ok_or_else(|| Error::limit("font directory size overflow"))?)
        .ok_or_else(|| Error::limit("font directory size overflow"))?;
    let mut entries = Vec::new();
    let mut seen = FxHashSet::default();
    for i in 0..num_tables {
        check_cancel(cancel)?;
        let eoff = 44usize
            .checked_add(i.checked_mul(20).ok_or_else(|| Error::invalid("WOFF directory offset overflow"))?)
            .ok_or_else(|| Error::invalid("WOFF directory offset overflow"))?;
        let tag_slice = slice_at(bytes, eoff, 4)?;
        let tag = [tag_slice[0], tag_slice[1], tag_slice[2], tag_slice[3]];
        if !seen.insert(tag) {
            return Err(Error::invalid("duplicate WOFF table"));
        }
        let offset = u64::from(read_u32(bytes, eoff + 4)?);
        let comp_len = u64::from(read_u32(bytes, eoff + 8)?);
        let orig_len = u64::from(read_u32(bytes, eoff + 12)?);
        if comp_len > orig_len {
            return Err(Error::invalid("WOFF compressed table larger than original"));
        }
        let table_end = offset.checked_add(comp_len).ok_or_else(|| Error::invalid("WOFF table offset overflow"))?;
        if offset < directory_size || table_end > declared_len {
            return Err(Error::invalid("WOFF table data out of bounds"));
        }
        let padded = round4(orig_len).ok_or_else(|| Error::limit("font size overflow"))?;
        expected_sfnt = expected_sfnt.checked_add(padded).ok_or_else(|| Error::limit("font size overflow"))?;
        if expected_sfnt > limits.max_font_bytes {
            return Err(Error::limit("font exceeds maximum size"));
        }
        entries.push(Woff1Entry {
            tag,
            offset: usize::try_from(offset).map_err(|_| Error::limit("font table offset too large"))?,
            comp_len: usize::try_from(comp_len).map_err(|_| Error::limit("font table too large"))?,
            orig_len,
        });
    }
    if expected_sfnt != total_sfnt_size {
        return Err(Error::invalid("WOFF totalSfntSize mismatch"));
    }

    let mut tables = Vec::new();
    for entry in entries {
        check_cancel(cancel)?;
        let src = slice_at(bytes, entry.offset, entry.comp_len)?;
        let orig_len = usize::try_from(entry.orig_len).map_err(|_| Error::limit("font table too large"))?;
        let data = if entry.comp_len < orig_len {
            decompress_zlib_table(src, orig_len, limits, cancel)?
        } else {
            let mut out = Vec::new();
            out.try_reserve_exact(orig_len).map_err(|_| Error::limit("out of memory reading font table"))?;
            out.extend_from_slice(src);
            out
        };
        if data.len() != orig_len {
            return Err(Error::invalid("WOFF table size mismatch"));
        }
        tables.push((entry.tag, data));
    }
    let out = build_sfnt(flavor, tables, limits, cancel)?;
    if out.len() as u64 != total_sfnt_size {
        return Err(Error::invalid("WOFF rebuilt size mismatch"));
    }
    Ok(out)
}

struct Woff2Entry {
    tag: [u8; 4],
    transformed: bool,
    stream_len: u32,
    data: Vec<u8>,
}

fn read_base128(data: &[u8], pos: &mut usize) -> Result<u32> {
    let mut accum: u32 = 0;
    for i in 0..5 {
        let b = *data.get(*pos).ok_or_else(|| Error::invalid("truncated WOFF2 UIntBase128"))?;
        *pos += 1;
        if i == 0 && b == 0x80 {
            return Err(Error::invalid("WOFF2 UIntBase128 leading zero"));
        }
        if accum & 0xFE00_0000 != 0 {
            return Err(Error::invalid("WOFF2 UIntBase128 overflow"));
        }
        accum = (accum << 7) | u32::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Ok(accum);
        }
    }
    Err(Error::invalid("WOFF2 UIntBase128 too long"))
}

fn read_255_u16(data: &[u8], pos: &mut usize) -> Result<u16> {
    let code = *data.get(*pos).ok_or_else(|| Error::invalid("truncated WOFF2 255UInt16"))?;
    *pos += 1;
    match code {
        253 => {
            let s = slice_at(data, *pos, 2)?;
            *pos += 2;
            Ok(u16::from_be_bytes([s[0], s[1]]))
        }
        254 => {
            let b = *data.get(*pos).ok_or_else(|| Error::invalid("truncated WOFF2 255UInt16"))?;
            *pos += 1;
            Ok(u16::from(b) + 506)
        }
        255 => {
            let b = *data.get(*pos).ok_or_else(|| Error::invalid("truncated WOFF2 255UInt16"))?;
            *pos += 1;
            Ok(u16::from(b) + 253)
        }
        other => Ok(u16::from(other)),
    }
}

fn decompress_brotli_stream(
    compressed: &[u8],
    expected_len: u64,
    limits: &Limits,
    cancel: Option<CancelFn<'_>>,
) -> Result<Vec<u8>> {
    if expected_len > limits.max_font_bytes {
        return Err(Error::limit("WOFF2 table stream exceeds maximum font size"));
    }
    let mut decoder = Decompressor::new(compressed, 4096);
    let mut out = Vec::new();
    let mut buf = [0u8; 8 * 1024];
    loop {
        check_cancel(cancel)?;
        match decoder.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let new_len = out.len().checked_add(n).ok_or_else(|| Error::limit("WOFF2 stream size overflow"))?;
                if new_len as u64 > expected_len {
                    return Err(Error::invalid("WOFF2 decompressed stream larger than declared"));
                }
                if new_len as u64 > limits.max_font_bytes {
                    return Err(Error::limit("WOFF2 table stream exceeds maximum font size"));
                }
                out.try_reserve(n).map_err(|_| Error::limit("out of memory decompressing WOFF2"))?;
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) => return Err(Error::invalid("invalid WOFF2 Brotli stream")),
        }
    }
    if out.len() as u64 != expected_len {
        return Err(Error::invalid("WOFF2 decompressed stream size mismatch"));
    }
    Ok(out)
}

fn unpack_woff2(bytes: &[u8], limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<Vec<u8>> {
    if bytes.len() < 48 {
        return Err(Error::invalid("truncated WOFF2 header"));
    }
    let flavor = read_u32(bytes, 4)?;
    let num_tables = usize::from(read_u16(bytes, 12)?);
    if num_tables == 0 {
        return Err(Error::invalid("WOFF2 has no tables"));
    }
    if num_tables > limits.max_font_tables {
        return Err(Error::limit("font has too many tables"));
    }
    let total_compressed_size = usize::try_from(read_u32(bytes, 20)?).map_err(|_| Error::limit("WOFF2 compressed data too large"))?;
    let mut pos = 48usize;
    let mut entries: Vec<Woff2Entry> = Vec::new();
    let mut seen = FxHashSet::default();
    let mut total_stream = 0u64;
    for _ in 0..num_tables {
        check_cancel(cancel)?;
        let flags = *bytes.get(pos).ok_or_else(|| Error::invalid("truncated WOFF2 table directory"))?;
        pos += 1;
        let tag_index = flags & 0x3F;
        let transform_version = flags >> 6;
        let tag = if tag_index == 63 {
            let s = slice_at(bytes, pos, 4)?;
            pos += 4;
            [s[0], s[1], s[2], s[3]]
        } else {
            *WOFF2_KNOWN_TAGS.get(tag_index as usize).ok_or_else(|| Error::invalid("invalid WOFF2 table tag index"))?
        };
        if !seen.insert(tag) {
            return Err(Error::invalid("duplicate WOFF2 table"));
        }
        let orig_len = read_base128(bytes, &mut pos)?;
        let is_glyf_loca = tag == *b"glyf" || tag == *b"loca";
        let transformed = if is_glyf_loca {
            match transform_version {
                0 => true,
                3 => false,
                _ => return Err(Error::invalid("invalid WOFF2 glyf/loca transform version")),
            }
        } else if tag == *b"hmtx" {
            match transform_version {
                0 => false,
                1 => true,
                _ => return Err(Error::invalid("invalid WOFF2 hmtx transform version")),
            }
        } else {
            if transform_version != 0 {
                return Err(Error::invalid("invalid WOFF2 table transform version"));
            }
            false
        };
        let stream_len = if transformed {
            let t = read_base128(bytes, &mut pos)?;
            if tag == *b"loca" && t != 0 {
                return Err(Error::invalid("WOFF2 loca transform length is nonzero"));
            }
            t
        } else {
            orig_len
        };
        total_stream = total_stream.checked_add(u64::from(stream_len)).ok_or_else(|| Error::limit("WOFF2 stream size overflow"))?;
        if total_stream > limits.max_font_bytes {
            return Err(Error::limit("WOFF2 table stream exceeds maximum font size"));
        }
        entries.push(Woff2Entry { tag, transformed, stream_len, data: Vec::new() });
    }
    let comp_end = pos.checked_add(total_compressed_size).ok_or_else(|| Error::invalid("WOFF2 compressed size overflow"))?;
    if comp_end > bytes.len() {
        return Err(Error::invalid("truncated WOFF2 compressed data"));
    }
    let compressed = &bytes[pos..comp_end];
    let stream = decompress_brotli_stream(compressed, total_stream, limits, cancel)?;

    let mut spos = 0usize;
    for entry in &mut entries {
        let len = usize::try_from(entry.stream_len).map_err(|_| Error::limit("WOFF2 table too large"))?;
        let end = spos.checked_add(len).ok_or_else(|| Error::invalid("WOFF2 table offset overflow"))?;
        if end > stream.len() {
            return Err(Error::invalid("truncated WOFF2 table stream"));
        }
        entry.data.try_reserve_exact(len).map_err(|_| Error::limit("out of memory reading WOFF2 table"))?;
        entry.data.extend_from_slice(&stream[spos..end]);
        spos = end;
    }
    if spos != stream.len() {
        return Err(Error::invalid("WOFF2 table stream size mismatch"));
    }
    drop(stream);

    reconstruct_woff2_tables(&mut entries, limits, cancel)?;
    let mut tables = Vec::new();
    tables.try_reserve_exact(entries.len()).map_err(|_| Error::limit("out of memory building font"))?;
    for entry in entries {
        tables.push((entry.tag, entry.data));
    }
    build_sfnt(flavor, tables, limits, cancel)
}

struct GlyfRecon {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    index_format: i16,
    x_mins: Vec<i16>,
}

fn decode_triplet(flag: u8, glyph: &[u8], pos: &mut usize) -> Result<(i32, i32)> {
    let flag_i = i32::from(flag);
    let n_bytes = if flag < 84 {
        1
    } else if flag < 120 {
        2
    } else if flag < 124 {
        3
    } else {
        4
    };
    let s = slice_at(glyph, *pos, n_bytes)?;
    *pos += n_bytes;
    let b0 = i32::from(s[0]);
    let b1 = if n_bytes > 1 { i32::from(s[1]) } else { 0 };
    let b2 = if n_bytes > 2 { i32::from(s[2]) } else { 0 };
    let b3 = if n_bytes > 3 { i32::from(s[3]) } else { 0 };
    let with_sign = |f: i32, value: i32| if f & 1 != 0 { value } else { -value };
    let (dx, dy) = if flag_i < 10 {
        (0, with_sign(flag_i, ((flag_i & 14) << 7) + b0))
    } else if flag_i < 20 {
        (with_sign(flag_i, (((flag_i - 10) & 14) << 7) + b0), 0)
    } else if flag_i < 84 {
        let b = flag_i - 20;
        let dx = with_sign(flag_i, 1 + (b & 0x30) + (b0 >> 4));
        let dy = with_sign(flag_i >> 1, 1 + ((b & 0x0C) << 2) + (b0 & 0x0F));
        (dx, dy)
    } else if flag_i < 120 {
        let b = flag_i - 84;
        let dx = with_sign(flag_i, 1 + ((b / 12) << 8) + b0);
        let dy = with_sign(flag_i >> 1, 1 + (((b % 12) >> 2) << 8) + b1);
        (dx, dy)
    } else if flag_i < 124 {
        let dx = with_sign(flag_i, (b0 << 4) + (b1 >> 4));
        let dy = with_sign(flag_i >> 1, ((b1 & 0x0F) << 8) + b2);
        (dx, dy)
    } else {
        let dx = with_sign(flag_i, (b0 << 8) + b1);
        let dy = with_sign(flag_i >> 1, (b2 << 8) + b3);
        (dx, dy)
    };
    Ok((dx, dy))
}

fn bit_is_set(bitmap: &[u8], gid: usize) -> bool {
    let byte = gid >> 3;
    let mask = 0x80u8 >> (gid & 7);
    bitmap.get(byte).is_some_and(|b| b & mask != 0)
}

fn take_bbox(bbox_data: &[u8], cursor: &mut usize) -> Result<(i16, i16, i16, i16)> {
    let s = slice_at(bbox_data, *cursor, 8)?;
    *cursor += 8;
    Ok((
        i16::from_be_bytes([s[0], s[1]]),
        i16::from_be_bytes([s[2], s[3]]),
        i16::from_be_bytes([s[4], s[5]]),
        i16::from_be_bytes([s[6], s[7]]),
    ))
}

fn append_limited(dest: &mut Vec<u8>, src: &[u8], limit: u64) -> Result<()> {
    let next = dest.len().checked_add(src.len()).ok_or_else(|| Error::limit("font size overflow"))?;
    if next as u64 > limit {
        return Err(Error::limit("font exceeds maximum size"));
    }
    dest.try_reserve(src.len()).map_err(|_| Error::limit("out of memory reconstructing font"))?;
    dest.extend_from_slice(src);
    Ok(())
}

fn reconstruct_glyf(data: &[u8], limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<GlyfRecon> {
    if data.len() < 36 {
        return Err(Error::invalid("truncated WOFF2 transformed glyf header"));
    }
    let version = read_u16(data, 0)?;
    if version != 0 {
        return Err(Error::invalid("unsupported WOFF2 glyf transform version"));
    }
    let option_flags = read_u16(data, 2)?;
    if option_flags & !1 != 0 {
        return Err(Error::invalid("invalid WOFF2 glyf option flags"));
    }
    let num_glyphs = usize::from(read_u16(data, 4)?);
    if num_glyphs == 0 {
        return Err(Error::invalid("WOFF2 glyf has no glyphs"));
    }
    let index_format_in = read_u16(data, 6)?;
    if index_format_in > 1 {
        return Err(Error::invalid("invalid WOFF2 glyph index format"));
    }
    let sizes = [
        read_u32(data, 8)?,
        read_u32(data, 12)?,
        read_u32(data, 16)?,
        read_u32(data, 20)?,
        read_u32(data, 24)?,
        read_u32(data, 28)?,
        read_u32(data, 32)?,
    ];
    let mut streams: Vec<&[u8]> = Vec::new();
    streams.try_reserve_exact(7).map_err(|_| Error::limit("out of memory parsing glyph streams"))?;
    let mut offset = 36usize;
    for size in sizes {
        let len = usize::try_from(size).map_err(|_| Error::limit("WOFF2 glyph stream too large"))?;
        let s = slice_at(data, offset, len)?;
        offset = offset.checked_add(len).ok_or_else(|| Error::invalid("WOFF2 glyph stream offset overflow"))?;
        streams.push(s);
    }
    let overlap_size = if option_flags & 1 != 0 { num_glyphs.div_ceil(8) } else { 0 };
    let overlap_bitmap = slice_at(data, offset, overlap_size)?;
    offset = offset.checked_add(overlap_size).ok_or_else(|| Error::invalid("WOFF2 glyph stream offset overflow"))?;
    if offset != data.len() {
        return Err(Error::invalid("WOFF2 transformed glyf size mismatch"));
    }
    let n_contour_stream = streams[0];
    let n_points_stream = streams[1];
    let flag_stream = streams[2];
    let glyph_stream = streams[3];
    let composite_stream = streams[4];
    let bbox_stream = streams[5];
    let instruction_stream = streams[6];

    if n_contour_stream.len() != num_glyphs.checked_mul(2).ok_or_else(|| Error::invalid("WOFF2 glyph count overflow"))? {
        return Err(Error::invalid("WOFF2 nContour stream size mismatch"));
    }
    let bbox_bitmap_size = ((num_glyphs + 31) >> 5) << 2;
    if bbox_stream.len() < bbox_bitmap_size {
        return Err(Error::invalid("truncated WOFF2 glyph bbox stream"));
    }
    let bbox_bitmap = &bbox_stream[..bbox_bitmap_size];
    let bbox_data = &bbox_stream[bbox_bitmap_size..];

    let limit = limits.max_font_bytes;
    let mut npoints_pos = 0usize;
    let mut flag_pos = 0usize;
    let mut glyph_pos = 0usize;
    let mut composite_pos = 0usize;
    let mut bbox_pos = 0usize;
    let mut instruction_pos = 0usize;

    let mut glyf: Vec<u8> = Vec::new();
    let mut loca_offsets: Vec<u32> = Vec::new();
    loca_offsets.try_reserve_exact(num_glyphs + 1).map_err(|_| Error::limit("out of memory reconstructing glyph offsets"))?;
    loca_offsets.push(0);
    let mut x_mins: Vec<i16> = Vec::new();
    x_mins.try_reserve_exact(num_glyphs).map_err(|_| Error::limit("out of memory reconstructing glyph metrics"))?;

    for gid in 0..num_glyphs {
        check_cancel(cancel)?;
        let n_contours = read_i16(n_contour_stream, gid * 2)?;
        let has_overlap = option_flags & 1 != 0 && bit_is_set(overlap_bitmap, gid);
        let mut glyph_bytes: Vec<u8> = Vec::new();
        let x_min: i16;

        if n_contours == 0 {
            x_min = 0;
        } else if n_contours > 0 {
            let contour_count = n_contours as usize;
            let mut end_pts: Vec<u16> = Vec::new();
            end_pts.try_reserve_exact(contour_count).map_err(|_| Error::limit("out of memory reconstructing glyph contours"))?;
            let mut end_point: i32 = -1;
            for _ in 0..contour_count {
                let pts = i32::from(read_255_u16(n_points_stream, &mut npoints_pos)?);
                if pts == 0 {
                    return Err(Error::invalid("WOFF2 contour has no points"));
                }
                end_point = end_point.checked_add(pts).ok_or_else(|| Error::invalid("WOFF2 glyph point count overflow"))?;
                if end_point > 65535 {
                    return Err(Error::invalid("WOFF2 glyph has too many points"));
                }
                end_pts.push(end_point as u16);
            }
            let n_points = (end_point + 1) as usize;
            let flag_end = flag_pos.checked_add(n_points).ok_or_else(|| Error::invalid("WOFF2 flag stream overflow"))?;
            if flag_end > flag_stream.len() {
                return Err(Error::invalid("truncated WOFF2 glyph flag stream"));
            }
            let flags_slice = &flag_stream[flag_pos..flag_end];
            flag_pos = flag_end;

            let mut points: Vec<(i32, i32)> = Vec::new();
            points.try_reserve_exact(n_points).map_err(|_| Error::limit("out of memory reconstructing glyph points"))?;
            let mut point_flags: Vec<u8> = Vec::new();
            point_flags.try_reserve_exact(n_points).map_err(|_| Error::limit("out of memory reconstructing glyph points"))?;
            let mut x: i32 = 0;
            let mut y: i32 = 0;
            for &flag_byte in flags_slice {
                let on_curve = flag_byte & 0x80 == 0;
                let flag = flag_byte & 0x7F;
                let (dx, dy) = decode_triplet(flag, glyph_stream, &mut glyph_pos)?;
                x = x.checked_add(dx).ok_or_else(|| Error::invalid("WOFF2 glyph coordinate overflow"))?;
                y = y.checked_add(dy).ok_or_else(|| Error::invalid("WOFF2 glyph coordinate overflow"))?;
                if !(i16::MIN as i32..=i16::MAX as i32).contains(&x) || !(i16::MIN as i32..=i16::MAX as i32).contains(&y) {
                    return Err(Error::invalid("WOFF2 glyph coordinate out of range"));
                }
                points.push((x, y));
                point_flags.push(u8::from(on_curve));
            }
            if has_overlap && !point_flags.is_empty() {
                point_flags[0] |= 0x40;
            }

            let instr_len = usize::from(read_255_u16(glyph_stream, &mut glyph_pos)?);
            let instr = slice_at(instruction_stream, instruction_pos, instr_len)?;
            instruction_pos += instr_len;

            let has_bbox = bit_is_set(bbox_bitmap, gid);
            let (x_min_v, y_min_v, x_max_v, y_max_v) = if has_bbox {
                take_bbox(bbox_data, &mut bbox_pos)?
            } else {
                let mut min_x = i32::MAX;
                let mut min_y = i32::MAX;
                let mut max_x = i32::MIN;
                let mut max_y = i32::MIN;
                for &(px, py) in &points {
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px);
                    max_y = max_y.max(py);
                }
                (min_x as i16, min_y as i16, max_x as i16, max_y as i16)
            };
            x_min = x_min_v;

            let est = 12u64
                .saturating_add((end_pts.len() as u64).saturating_mul(2))
                .saturating_add(instr_len as u64)
                .saturating_add((n_points as u64).saturating_mul(5));
            let total_needed = (glyf.len() as u64).checked_add(est).ok_or_else(|| Error::limit("font size overflow"))?;
            if est > limit || total_needed > limit {
                return Err(Error::limit("font exceeds maximum size"));
            }
            let est_usize = usize::try_from(est).map_err(|_| Error::limit("font glyph too large"))?;
            glyph_bytes.try_reserve_exact(est_usize).map_err(|_| Error::limit("out of memory reconstructing glyph"))?;
            glyph_bytes.extend_from_slice(&n_contours.to_be_bytes());
            glyph_bytes.extend_from_slice(&x_min_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&y_min_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&x_max_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&y_max_v.to_be_bytes());
            for &e in &end_pts {
                glyph_bytes.extend_from_slice(&e.to_be_bytes());
            }
            glyph_bytes.extend_from_slice(&(instr_len as u16).to_be_bytes());
            glyph_bytes.extend_from_slice(instr);
            glyph_bytes.extend_from_slice(&point_flags);
            let mut prev_x = 0i32;
            for &(px, _) in &points {
                let delta = px - prev_x;
                if !(i16::MIN as i32..=i16::MAX as i32).contains(&delta) {
                    return Err(Error::invalid("WOFF2 glyph x delta out of range"));
                }
                glyph_bytes.extend_from_slice(&(delta as i16).to_be_bytes());
                prev_x = px;
            }
            let mut prev_y = 0i32;
            for &(_, py) in &points {
                let delta = py - prev_y;
                if !(i16::MIN as i32..=i16::MAX as i32).contains(&delta) {
                    return Err(Error::invalid("WOFF2 glyph y delta out of range"));
                }
                glyph_bytes.extend_from_slice(&(delta as i16).to_be_bytes());
                prev_y = py;
            }
        } else if n_contours == -1 {
            let comp_start = composite_pos;
            let mut have_instructions = false;
            let mut more = true;
            while more {
                if composite_pos.checked_add(4).is_none_or(|end| end > composite_stream.len()) {
                    return Err(Error::invalid("truncated WOFF2 composite glyph"));
                }
                let flags = read_u16(composite_stream, composite_pos)?;
                let glyph_index = read_u16(composite_stream, composite_pos + 2)?;
                if usize::from(glyph_index) >= num_glyphs {
                    return Err(Error::invalid("WOFF2 composite glyph index out of range"));
                }
                let mut len = 4usize;
                if flags & 0x0001 != 0 {
                    len += 4;
                } else {
                    len += 2;
                }
                if flags & 0x0080 != 0 {
                    len += 8;
                } else if flags & 0x0040 != 0 {
                    len += 4;
                } else if flags & 0x0008 != 0 {
                    len += 2;
                }
                let next_pos = composite_pos.checked_add(len).ok_or_else(|| Error::invalid("WOFF2 composite glyph overflow"))?;
                if next_pos > composite_stream.len() {
                    return Err(Error::invalid("truncated WOFF2 composite glyph"));
                }
                composite_pos = next_pos;
                have_instructions |= flags & 0x0100 != 0;
                more = flags & 0x0020 != 0;
            }
            let components = &composite_stream[comp_start..composite_pos];
            if !bit_is_set(bbox_bitmap, gid) {
                return Err(Error::invalid("WOFF2 composite glyph missing bounding box"));
            }
            let (x_min_v, y_min_v, x_max_v, y_max_v) = take_bbox(bbox_data, &mut bbox_pos)?;
            x_min = x_min_v;
            let mut instr_bytes: &[u8] = &[];
            if have_instructions {
                let instr_len = usize::from(read_255_u16(glyph_stream, &mut glyph_pos)?);
                instr_bytes = slice_at(instruction_stream, instruction_pos, instr_len)?;
                instruction_pos += instr_len;
            }
            let est = 10u64
                .saturating_add(components.len() as u64)
                .saturating_add(if have_instructions { 2u64.saturating_add(instr_bytes.len() as u64) } else { 0 });
            let total_needed = (glyf.len() as u64).checked_add(est).ok_or_else(|| Error::limit("font size overflow"))?;
            if est > limit || total_needed > limit {
                return Err(Error::limit("font exceeds maximum size"));
            }
            let est_usize = usize::try_from(est).map_err(|_| Error::limit("font glyph too large"))?;
            glyph_bytes.try_reserve_exact(est_usize).map_err(|_| Error::limit("out of memory reconstructing glyph"))?;
            glyph_bytes.extend_from_slice(&(-1i16).to_be_bytes());
            glyph_bytes.extend_from_slice(&x_min_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&y_min_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&x_max_v.to_be_bytes());
            glyph_bytes.extend_from_slice(&y_max_v.to_be_bytes());
            glyph_bytes.extend_from_slice(components);
            if have_instructions {
                glyph_bytes.extend_from_slice(&(instr_bytes.len() as u16).to_be_bytes());
                glyph_bytes.extend_from_slice(instr_bytes);
            }
        } else {
            return Err(Error::invalid("invalid WOFF2 glyph contour count"));
        }

        append_limited(&mut glyf, &glyph_bytes, limit)?;
        if glyf.len() & 1 != 0 {
            append_limited(&mut glyf, &[0], limit)?;
        }
        x_mins.push(x_min);
        let offset_u32 = u32::try_from(glyf.len()).map_err(|_| Error::limit("glyf table too large"))?;
        loca_offsets.push(offset_u32);
    }

    if npoints_pos != n_points_stream.len()
        || flag_pos != flag_stream.len()
        || glyph_pos != glyph_stream.len()
        || composite_pos != composite_stream.len()
        || bbox_pos != bbox_data.len()
        || instruction_pos != instruction_stream.len()
    {
        return Err(Error::invalid("WOFF2 glyf streams not fully consumed"));
    }

    let final_format = if index_format_in == 1 {
        1u16
    } else if (glyf.len() as u64) <= 0x1_FFFE && loca_offsets.iter().all(|off| off & 1 == 0) {
        0u16
    } else {
        1u16
    };
    let mut loca = Vec::new();
    if final_format == 0 {
        loca.try_reserve_exact(loca_offsets.len().checked_mul(2).ok_or_else(|| Error::limit("loca table too large"))?)
            .map_err(|_| Error::limit("out of memory reconstructing loca"))?;
        for off in loca_offsets {
            let short = off / 2;
            let short = u16::try_from(short).map_err(|_| Error::invalid("short loca offset out of range"))?;
            loca.extend_from_slice(&short.to_be_bytes());
        }
    } else {
        loca.try_reserve_exact(loca_offsets.len().checked_mul(4).ok_or_else(|| Error::limit("loca table too large"))?)
            .map_err(|_| Error::limit("out of memory reconstructing loca"))?;
        for off in loca_offsets {
            loca.extend_from_slice(&off.to_be_bytes());
        }
    }
    if loca.len() as u64 > limit {
        return Err(Error::limit("font exceeds maximum size"));
    }
    Ok(GlyfRecon { glyf, loca, index_format: final_format as i16, x_mins })
}

fn read_loca_offset(loca: &[u8], format: i16, index: usize) -> Result<u32> {
    match format {
        0 => {
            let off = index.checked_mul(2).ok_or_else(|| Error::invalid("loca index overflow"))?;
            Ok(u32::from(read_u16(loca, off)?) * 2)
        }
        1 => {
            let off = index.checked_mul(4).ok_or_else(|| Error::invalid("loca index overflow"))?;
            read_u32(loca, off)
        }
        _ => Err(Error::invalid("invalid head indexToLocFormat")),
    }
}

fn glyph_x_mins_from_sfnt(head: &[u8], loca: &[u8], glyf: &[u8]) -> Result<Vec<i16>> {
    if head.len() < 52 {
        return Err(Error::invalid("truncated head table"));
    }
    let format = read_i16(head, 50)?;
    let entry_size = if format == 0 {
        2usize
    } else if format == 1 {
        4usize
    } else {
        return Err(Error::invalid("invalid head indexToLocFormat"));
    };
    if loca.len() & (entry_size - 1) != 0 {
        return Err(Error::invalid("misaligned loca table"));
    }
    let count = loca.len() / entry_size;
    if count < 2 {
        return Err(Error::invalid("empty loca table"));
    }
    let glyph_count = count - 1;
    if glyph_count > usize::from(u16::MAX) {
        return Err(Error::invalid("too many glyphs for loca table"));
    }
    let mut x_mins = Vec::new();
    x_mins.try_reserve_exact(glyph_count).map_err(|_| Error::limit("out of memory reading glyph metrics"))?;
    let mut prev = read_loca_offset(loca, format, 0)?;
    if prev as usize > glyf.len() {
        return Err(Error::invalid("loca offset out of bounds"));
    }
    for gid in 0..glyph_count {
        let next = read_loca_offset(loca, format, gid + 1)?;
        if next < prev || next as usize > glyf.len() {
            return Err(Error::invalid("loca offsets are not monotonic"));
        }
        let start = prev as usize;
        let end = next as usize;
        let len = end - start;
        let x_min = if len == 0 {
            0
        } else if len < 10 {
            return Err(Error::invalid("truncated glyph header"));
        } else {
            read_i16(glyf, start + 2)?
        };
        x_mins.push(x_min);
        prev = next;
    }
    Ok(x_mins)
}

fn reconstruct_hmtx(data: &[u8], x_mins: &[i16], num_hmetrics: usize) -> Result<Vec<u8>> {
    let flags = *data.first().ok_or_else(|| Error::invalid("empty transformed WOFF2 hmtx"))?;
    if flags & 0xFC != 0 {
        return Err(Error::invalid("reserved WOFF2 hmtx flags set"));
    }
    let has_lsb_array = flags & 1 == 0;
    let has_side_bearings = flags & 2 == 0;
    if has_lsb_array && has_side_bearings {
        return Err(Error::invalid("invalid WOFF2 hmtx flags"));
    }
    let num_glyphs = x_mins.len();
    if num_glyphs == 0 {
        return Err(Error::invalid("WOFF2 hmtx has no glyphs"));
    }
    let n_metrics = num_hmetrics.min(num_glyphs);
    if n_metrics == 0 {
        return Err(Error::invalid("WOFF2 hmtx has no metrics"));
    }
    let mut pos = 1usize;
    let adv_len = n_metrics.checked_mul(2).ok_or_else(|| Error::invalid("hmtx size overflow"))?;
    let adv_slice = slice_at(data, pos, adv_len)?;
    pos += adv_len;
    let lsb_slice = if has_lsb_array {
        let s = slice_at(data, pos, adv_len)?;
        pos += adv_len;
        Some(s)
    } else {
        None
    };
    let side_count = num_glyphs - n_metrics;
    let side_len = side_count.checked_mul(2).ok_or_else(|| Error::invalid("hmtx size overflow"))?;
    let side_slice = if has_side_bearings {
        let s = slice_at(data, pos, side_len)?;
        pos += side_len;
        Some(s)
    } else {
        None
    };
    if pos != data.len() {
        return Err(Error::invalid("extra transformed WOFF2 hmtx data"));
    }
    let out_len = n_metrics
        .checked_mul(4)
        .and_then(|v| side_count.checked_mul(2).and_then(|w| v.checked_add(w)))
        .ok_or_else(|| Error::invalid("hmtx size overflow"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).map_err(|_| Error::limit("out of memory reconstructing hmtx"))?;
    for i in 0..n_metrics {
        let adv = u16::from_be_bytes([adv_slice[2 * i], adv_slice[2 * i + 1]]);
        let lsb = if let Some(s) = lsb_slice {
            i16::from_be_bytes([s[2 * i], s[2 * i + 1]])
        } else {
            x_mins[i]
        };
        out.extend_from_slice(&adv.to_be_bytes());
        out.extend_from_slice(&lsb.to_be_bytes());
    }
    for i in 0..side_count {
        let lsb = if let Some(s) = side_slice {
            i16::from_be_bytes([s[2 * i], s[2 * i + 1]])
        } else {
            x_mins[n_metrics + i]
        };
        out.extend_from_slice(&lsb.to_be_bytes());
    }
    Ok(out)
}

fn reconstruct_woff2_tables(entries: &mut Vec<Woff2Entry>, limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<()> {
    let glyf_idx = entries.iter().position(|e| &e.tag == b"glyf");
    let loca_idx = entries.iter().position(|e| &e.tag == b"loca");
    let hmtx_idx = entries.iter().position(|e| &e.tag == b"hmtx");
    let head_idx = entries.iter().position(|e| &e.tag == b"head");
    let hhea_idx = entries.iter().position(|e| &e.tag == b"hhea");
    let glyf_transformed = glyf_idx.is_some_and(|i| entries[i].transformed);
    let loca_transformed = loca_idx.is_some_and(|i| entries[i].transformed);
    if loca_transformed && !glyf_transformed {
        return Err(Error::invalid("WOFF2 transformed loca without transformed glyf"));
    }
    let mut x_mins: Option<Vec<i16>> = None;
    let mut final_index_format: Option<i16> = None;
    if let Some(gi) = glyf_idx
        && glyf_transformed
    {
        let GlyfRecon { glyf, loca, index_format, x_mins: mins } = reconstruct_glyf(&entries[gi].data, limits, cancel)?;
        entries[gi].data = glyf;
        final_index_format = Some(index_format);
        x_mins = Some(mins);
        if let Some(li) = loca_idx {
            entries[li].data = loca;
        } else {
            entries.push(Woff2Entry { tag: *b"loca", transformed: true, stream_len: 0, data: loca });
        }
    }
    if let Some(hi) = hmtx_idx
        && entries[hi].transformed
    {
        let mins = if let Some(m) = x_mins {
            m
        } else {
            let gi = glyf_idx.ok_or_else(|| Error::invalid("WOFF2 transformed hmtx without glyf"))?;
            let li = loca_idx.ok_or_else(|| Error::invalid("WOFF2 glyph locations missing"))?;
            let hd = head_idx.ok_or_else(|| Error::invalid("WOFF2 head table missing"))?;
            glyph_x_mins_from_sfnt(&entries[hd].data, &entries[li].data, &entries[gi].data)?
        };
        let hh = hhea_idx.ok_or_else(|| Error::invalid("WOFF2 hhea table missing"))?;
        let num_hmetrics = {
            let hhea = &entries[hh].data;
            if hhea.len() < 36 {
                return Err(Error::invalid("truncated WOFF2 hhea table"));
            }
            usize::from(u16::from_be_bytes([hhea[34], hhea[35]]))
        };
        let reconstructed = reconstruct_hmtx(&entries[hi].data, &mins, num_hmetrics)?;
        entries[hi].data = reconstructed;
    }
    if let Some(fmt) = final_index_format {
        let hd = head_idx.ok_or_else(|| Error::invalid("WOFF2 head table missing"))?;
        let head = &mut entries[hd].data;
        if head.len() < 52 {
            return Err(Error::invalid("truncated WOFF2 head table"));
        }
        head[50..52].copy_from_slice(&fmt.to_be_bytes());
    }
    Ok(())
}

/// Unpack WOFF 1/2 bytes or validate and copy a plain SFNT font, bounded by limits.
pub fn unpack_font(bytes: &[u8], limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    if bytes.len() < 4 {
        return Err(Error::invalid("font data too short"));
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if magic == *b"\x00\x01\x00\x00" || magic == *b"OTTO" || magic == *b"true" || magic == *b"ttcf" {
        if bytes.len() as u64 > limits.max_font_bytes {
            return Err(Error::limit("font exceeds maximum size"));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(bytes.len()).map_err(|_| Error::limit("out of memory copying font"))?;
        out.extend_from_slice(bytes);
        return Ok(out);
    }
    if magic == *b"wOFF" {
        return unpack_woff1(bytes, limits, cancel);
    }
    if magic == *b"wOF2" {
        return unpack_woff2(bytes, limits, cancel);
    }
    Err(Error::unsupported("unrecognized font format"))
}

/// Return true when bytes contains a parseable SFNT face at the given index.
#[allow(dead_code)]
pub fn is_valid_sfnt(bytes: &[u8], index: u32) -> bool {
    skrifa::FontRef::from_index(bytes, index).is_ok()
}