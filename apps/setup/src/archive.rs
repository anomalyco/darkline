//! The app's files appended to the setup PE as an overlay, so the release workflow can sign every
//! inner executable and DLL before packing and then sign the finished setup without rebuilding:
//!
//! ```text
//! [ unsigned PE stub (0..image_end) ]
//! [ zstd-compressed RDRPACK1 stream (payload_len bytes) ]
//! [ 0..7 zero bytes aligning the trailer end to 8 bytes ]
//! [ 32-byte trailer: payload_offset u64, payload_len u64, uncompressed_len u64, "RDRTAIL1" ]
//! [ optional 0..7 zero bytes + WIN_CERTIFICATE appended by Authenticode signing ]
//! ```
//!
//! Inside the zstd stream: `MAGIC`, then each file as its path's length (u32 LE), its path (UTF-8,
//! `/`-separated, relative), its size (u64 LE) and its bytes, then a zero length. Written out as
//! it's decompressed.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

const MAGIC: &[u8; 8] = b"RDRPACK1";
const TRAILER_MAGIC: &[u8; 8] = b"RDRTAIL1";
const TRAILER_LEN: u64 = 32;
const MAX_NAME_LEN: usize = 4096;
const IMAGE_DIRECTORY_ENTRY_SECURITY: u64 = 4;
const DAMAGED: &str = "the app in this setup is damaged";

/// Where the compressed payload lives inside the setup executable, and its unpacked size for the
/// progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlay {
    pub offset: u64,
    pub len: u64,
    pub uncompressed_len: u64,
}

/// Locates the appended payload in a PE32 or PE32+ executable, stopping before any trailing
/// Authenticode certificate table (`IMAGE_DIRECTORY_ENTRY_SECURITY`). Returns `Ok(None)` for a
/// bare stub with no overlay (such as `uninstall.exe`).
pub fn find_overlay<R: Read + Seek>(r: &mut R) -> Result<Option<Overlay>, String> {
    let (image_end, signed_end, has_cert) = pe_bounds(r)?;
    let mut end = signed_end;
    // signtool aligns WIN_CERTIFICATE to an 8-byte boundary by inserting 0..7 zero bytes before
    // the certificate table; TRAILER_MAGIC ends with a non-zero byte, so stripping them is exact.
    if has_cert {
        let probe = (end - image_end).min(7) as usize;
        let mut tail = [0u8; 7];
        read_at(r, end - probe as u64, &mut tail[..probe])?;
        let zeros = tail[..probe].iter().rev().take_while(|&&b| b == 0).count();
        end -= zeros as u64;
    }
    if end == image_end {
        return Ok(None);
    }
    if end - image_end < TRAILER_LEN {
        return Err(DAMAGED.into());
    }
    let trailer_start = end - TRAILER_LEN;
    let mut trailer = [0u8; TRAILER_LEN as usize];
    read_at(r, trailer_start, &mut trailer)?;
    if &trailer[24..32] != TRAILER_MAGIC {
        return Err(DAMAGED.into());
    }
    let offset = u64::from_le_bytes(trailer[0..8].try_into().unwrap());
    let len = u64::from_le_bytes(trailer[8..16].try_into().unwrap());
    let uncompressed_len = u64::from_le_bytes(trailer[16..24].try_into().unwrap());
    let payload_end = offset.checked_add(len).ok_or(DAMAGED)?;
    if offset != image_end || len == 0 || payload_end > trailer_start || trailer_start - payload_end >= 8 {
        return Err(DAMAGED.into());
    }
    let pad_len = (trailer_start - payload_end) as usize;
    if pad_len > 0 {
        let mut pad = [0u8; 7];
        read_at(r, payload_end, &mut pad[..pad_len])?;
        if pad[..pad_len].iter().any(|&b| b != 0) {
            return Err(DAMAGED.into());
        }
    }
    Ok(Some(Overlay { offset, len, uncompressed_len }))
}

/// Returns `(image_end, signed_end, has_cert)` for a PE32 or PE32+ file. `image_end` is the end of
/// all headers and raw section data; `signed_end` is the start of the Authenticode certificate
/// table when present (which must extend to EOF), or EOF when unsigned.
fn pe_bounds<R: Read + Seek>(r: &mut R) -> Result<(u64, u64, bool), String> {
    let file_len = r.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    if file_len < 64 {
        return Err(DAMAGED.into());
    }
    let mut dos = [0u8; 64];
    read_at(r, 0, &mut dos)?;
    if &dos[0..2] != b"MZ" {
        return Err(DAMAGED.into());
    }
    let pe = u32::from_le_bytes(dos[0x3C..0x40].try_into().unwrap()) as u64;
    let opt = pe.checked_add(24).filter(|&end| end <= file_len).ok_or(DAMAGED)?;
    let mut coff = [0u8; 24];
    read_at(r, pe, &mut coff)?;
    if &coff[0..4] != b"PE\0\0" {
        return Err(DAMAGED.into());
    }
    let num_sections = u16::from_le_bytes(coff[6..8].try_into().unwrap()) as u64;
    let opt_size = u16::from_le_bytes(coff[20..22].try_into().unwrap()) as u64;
    if opt_size < 2 || opt.checked_add(opt_size).is_none_or(|end| end > file_len) {
        return Err(DAMAGED.into());
    }
    let mut magic = [0u8; 2];
    read_at(r, opt, &mut magic)?;
    let (rva_count_off, dirs_off) = match u16::from_le_bytes(magic) {
        0x010B => (92u64, 96u64),   // PE32
        0x020B => (108u64, 112u64), // PE32+ (x64, arm64)
        _ => return Err(DAMAGED.into()),
    };
    if opt_size < dirs_off {
        return Err(DAMAGED.into());
    }
    let mut u32_buf = [0u8; 4];
    read_at(r, opt + 60, &mut u32_buf)?;
    let size_of_headers = u32::from_le_bytes(u32_buf) as u64;
    read_at(r, opt + rva_count_off, &mut u32_buf)?;
    let num_dirs = u32::from_le_bytes(u32_buf) as u64;

    let sections = opt + opt_size;
    let sections_end = num_sections.checked_mul(40).and_then(|n| sections.checked_add(n)).filter(|&end| end <= file_len).ok_or(DAMAGED)?;
    let mut image_end = size_of_headers.max(sections_end);
    let mut sec = [0u8; 40];
    for i in 0..num_sections {
        read_at(r, sections + i * 40, &mut sec)?;
        let raw_size = u32::from_le_bytes(sec[16..20].try_into().unwrap()) as u64;
        let raw_ptr = u32::from_le_bytes(sec[20..24].try_into().unwrap()) as u64;
        if raw_size > 0 {
            let sec_end = raw_ptr.checked_add(raw_size).filter(|&end| end <= file_len).ok_or(DAMAGED)?;
            image_end = image_end.max(sec_end);
        }
    }
    if image_end > file_len {
        return Err(DAMAGED.into());
    }

    // Unlike other data directories, IMAGE_DIRECTORY_ENTRY_SECURITY holds a raw file offset, not
    // an RVA, and Authenticode places the certificate table at the very end of the file.
    let (cert_off, cert_size) = if num_dirs > IMAGE_DIRECTORY_ENTRY_SECURITY {
        let dir_off = dirs_off + IMAGE_DIRECTORY_ENTRY_SECURITY * 8;
        if opt_size < dir_off + 8 {
            return Err(DAMAGED.into());
        }
        let mut dir = [0u8; 8];
        read_at(r, opt + dir_off, &mut dir)?;
        (u32::from_le_bytes(dir[0..4].try_into().unwrap()) as u64, u32::from_le_bytes(dir[4..8].try_into().unwrap()) as u64)
    } else {
        (0, 0)
    };
    match (cert_off, cert_size) {
        (0, 0) => Ok((image_end, file_len, false)),
        (0, _) | (_, 0) => Err(DAMAGED.into()),
        (off, size) if off >= image_end && off.checked_add(size) == Some(file_len) => Ok((image_end, off, true)),
        _ => Err(DAMAGED.into()),
    }
}

fn read_at<R: Read + Seek>(r: &mut R, offset: u64, buf: &mut [u8]) -> Result<(), String> {
    r.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    r.read_exact(buf).map_err(|_| DAMAGED.to_string())
}

/// Writes the files in `packed` under `to`, calling `progress` with the bytes written so far.
pub fn unpack<R: Read>(packed: R, to: &Path, progress: &mut dyn FnMut(u64)) -> Result<(), String> {
    let mut z = zstd::stream::read::Decoder::new(packed).map_err(|e| e.to_string())?;
    z.window_log_max(27).map_err(|e| e.to_string())?;
    let mut magic = [0u8; 8];
    z.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic != MAGIC {
        return Err(DAMAGED.into());
    }
    let mut done = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut len = [0u8; 4];
        z.read_exact(&mut len).map_err(|e| e.to_string())?;
        let len = u32::from_le_bytes(len) as usize;
        if len == 0 {
            let mut extra = [0u8; 1];
            if z.read(&mut extra).map_err(|e| e.to_string())? != 0 {
                return Err(DAMAGED.into());
            }
            return Ok(());
        }
        if len > MAX_NAME_LEN {
            return Err(DAMAGED.into());
        }
        let mut name = vec![0u8; len];
        z.read_exact(&mut name).map_err(|e| e.to_string())?;
        let name = String::from_utf8(name).map_err(|_| DAMAGED.to_string())?;
        let path = to.join(relative(&name).ok_or(DAMAGED)?);
        let mut size = [0u8; 8];
        z.read_exact(&mut size).map_err(|e| e.to_string())?;
        let mut left = u64::from_le_bytes(size);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let mut file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        while left > 0 {
            let n = (left as usize).min(buf.len());
            z.read_exact(&mut buf[..n]).map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut file, &buf[..n]).map_err(|e| format!("{}: {e}", path.display()))?;
            left -= n as u64;
            done += n as u64;
            progress(done);
        }
    }
}

/// A packed path as a relative path that stays inside the folder it's written to: no root, no
/// drive, no backslash, no NUL, no `.` or `..`.
fn relative(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['\\', ':', '\0']) {
        return None;
    }
    let mut p = PathBuf::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        p.push(part);
    }
    p.components().all(|c| matches!(c, Component::Normal(_))).then_some(p).filter(|p| p.components().next().is_some())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};
    use std::path::PathBuf;

    use super::{MAGIC, Overlay, TRAILER_MAGIC, find_overlay, unpack};

    /// Builds a minimal valid PE32 (`pe32_plus = false`) or PE32+ (`pe32_plus = true`) image with
    /// one `.text` section and an empty `IMAGE_DIRECTORY_ENTRY_SECURITY` slot.
    fn make_pe(pe32_plus: bool, machine: u16, section_len: usize) -> (Vec<u8>, usize) {
        let pe = 0x80usize;
        let (magic, opt_size, rva_count_off, dirs_off) = if pe32_plus { (0x020Bu16, 240usize, 108usize, 112usize) } else { (0x010Bu16, 224usize, 92usize, 96usize) };
        let opt = pe + 24;
        let sections = opt + opt_size;
        let headers_end = 0x200usize;
        assert!(sections + 40 <= headers_end);
        let mut img = vec![0u8; headers_end + section_len];
        img[0..2].copy_from_slice(b"MZ");
        img[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        img[pe..pe + 4].copy_from_slice(b"PE\0\0");
        img[pe + 4..pe + 6].copy_from_slice(&machine.to_le_bytes());
        img[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
        img[pe + 20..pe + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
        img[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
        img[opt + 60..opt + 64].copy_from_slice(&(headers_end as u32).to_le_bytes()); // SizeOfHeaders
        img[opt + rva_count_off..opt + rva_count_off + 4].copy_from_slice(&16u32.to_le_bytes());
        img[sections..sections + 5].copy_from_slice(b".text");
        img[sections + 16..sections + 20].copy_from_slice(&(section_len as u32).to_le_bytes());
        img[sections + 20..sections + 24].copy_from_slice(&(headers_end as u32).to_le_bytes());
        for (i, b) in img[headers_end..].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(31).wrapping_add(7);
        }
        (img, opt + dirs_off + 4 * 8)
    }

    fn encode_payload(files: &[(&str, &[u8])]) -> (Vec<u8>, u64) {
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        let mut total = 0u64;
        for (name, data) in files {
            raw.extend_from_slice(&(name.len() as u32).to_le_bytes());
            raw.extend_from_slice(name.as_bytes());
            raw.extend_from_slice(&(data.len() as u64).to_le_bytes());
            raw.extend_from_slice(data);
            total += data.len() as u64;
        }
        raw.extend_from_slice(&0u32.to_le_bytes());
        let mut enc = zstd::stream::Encoder::new(Vec::new(), 3).unwrap();
        enc.write_all(&raw).unwrap();
        (enc.finish().unwrap(), total)
    }

    fn append_overlay(stub: &[u8], packed: &[u8], uncompressed_len: u64, align: bool) -> Vec<u8> {
        let mut out = Vec::from(stub);
        out.extend_from_slice(packed);
        if align {
            let pad = (8 - (out.len() % 8)) % 8;
            out.resize(out.len() + pad, 0);
        }
        out.extend_from_slice(&(stub.len() as u64).to_le_bytes());
        out.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        out.extend_from_slice(&uncompressed_len.to_le_bytes());
        out.extend_from_slice(TRAILER_MAGIC);
        out
    }

    /// Simulates `signtool`: pads to an 8-byte boundary with zeros, appends a `WIN_CERTIFICATE`
    /// block, and writes its raw file offset and size to `IMAGE_DIRECTORY_ENTRY_SECURITY`.
    fn fake_sign(mut img: Vec<u8>, sec_dir: usize, cert_len: usize) -> Vec<u8> {
        let pad = (8 - (img.len() % 8)) % 8;
        img.resize(img.len() + pad, 0);
        let cert_off = img.len();
        let mut cert = vec![0xA5u8; cert_len];
        cert[0..4].copy_from_slice(&(cert_len as u32).to_le_bytes());
        cert[4..6].copy_from_slice(&0x0200u16.to_le_bytes()); // WIN_CERT_REVISION_2_0
        cert[6..8].copy_from_slice(&0x0002u16.to_le_bytes()); // WIN_CERT_TYPE_PKCS_SIGNED_DATA
        img.extend_from_slice(&cert);
        img[sec_dir..sec_dir + 4].copy_from_slice(&(cert_off as u32).to_le_bytes());
        img[sec_dir + 4..sec_dir + 8].copy_from_slice(&(cert_len as u32).to_le_bytes());
        img
    }

    /// A packed path never leaves the install folder.
    #[test]
    fn packed_paths_stay_inside_the_install_folder() {
        for bad in ["../evil.exe", "a/../../evil.exe", "/evil.exe", "C:/evil.exe", "C:evil.exe", "\\\\server\\share\\x", "a\\b.exe", "a//b.exe", "a/./b.exe", "a\0b.exe", ""] {
            assert_eq!(super::relative(bad), None, "{bad}");
        }
        let expected: PathBuf = ["bin", "cli.exe"].iter().collect();
        assert_eq!(super::relative("bin/cli.exe"), Some(expected));
    }

    /// Bare stubs (uninstall.exe) report no overlay, both unsigned and Authenticode-signed.
    #[test]
    fn bare_stub_has_no_overlay() {
        for (pe32_plus, machine) in [(false, 0x014C), (true, 0x8664), (true, 0xAA64)] {
            for extra in 0..8 {
                let (stub, sec_dir) = make_pe(pe32_plus, machine, 0x100 + extra);
                assert_eq!(find_overlay(&mut Cursor::new(&stub)).unwrap(), None);
                let signed = fake_sign(stub, sec_dir, 64);
                assert_eq!(find_overlay(&mut Cursor::new(&signed)).unwrap(), None);
            }
        }
    }

    /// Overlay round-trips every inner binary byte for byte for PE32 and PE32+ (x64, arm64),
    /// unsigned and Authenticode-signed, across all 0..7 signtool alignment padding lengths.
    #[test]
    fn overlay_round_trips_unsigned_and_signed_with_alignment_padding() {
        let files: [(&str, &[u8]); 4] = [
            ("app-desktop.exe", b"MZ\x90\x00desktop-signed-bytes\x00\xff"),
            ("app-shell.dll", b"MZ\x90\x00shell-dll-signed-bytes"),
            ("bin/cli.exe", b"MZ\x90\x00cli-signed-bytes-12345"),
            ("uninstall.exe", b"MZ\x90\x00uninstall-signed-bytes"),
        ];
        let (packed, total) = encode_payload(&files);

        for (pe32_plus, machine) in [(false, 0x014C), (true, 0x8664), (true, 0xAA64)] {
            for extra in 0..8 {
                let (stub, sec_dir) = make_pe(pe32_plus, machine, 0x100 + extra);
                let want = Overlay { offset: stub.len() as u64, len: packed.len() as u64, uncompressed_len: total };
                for align in [true, false] {
                    let unsigned = append_overlay(&stub, &packed, total, align);
                    if align {
                        assert_eq!(unsigned.len() % 8, 0);
                    }
                    assert_eq!(find_overlay(&mut Cursor::new(&unsigned)).unwrap(), Some(want));
                    let signed = fake_sign(unsigned, sec_dir, 128);
                    assert_eq!(find_overlay(&mut Cursor::new(&signed)).unwrap(), Some(want));
                }
            }
        }

        // Unpack from a signed PE32+ image and verify exact byte-for-byte contents.
        let (stub, sec_dir) = make_pe(true, 0x8664, 0x103);
        let signed = fake_sign(append_overlay(&stub, &packed, total, true), sec_dir, 256);
        let mut cur = Cursor::new(&signed);
        let ov = find_overlay(&mut cur).unwrap().unwrap();
        cur.set_position(ov.offset);
        let dir = std::env::temp_dir().join(format!("reader-setup-archive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut last_done = 0u64;
        unpack(cur.take(ov.len), &dir, &mut |done| last_done = done).unwrap();
        assert_eq!(last_done, total);
        for (rel, expected) in files {
            let path: PathBuf = std::iter::once(dir.as_path()).chain(rel.split('/').map(std::path::Path::new)).collect();
            assert_eq!(std::fs::read(&path).unwrap(), expected, "{rel}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Corrupt, truncated or tampered PE headers, certificate tables and trailers are rejected.
    #[test]
    fn rejects_corrupt_pe_and_trailer() {
        let (packed, total) = encode_payload(&[("bin/cli.exe", b"MZdata")]);
        let (stub, sec_dir) = make_pe(true, 0x8664, 0x100);
        let good = append_overlay(&stub, &packed, total, true);

        // Not a PE / truncated DOS header.
        assert!(find_overlay(&mut Cursor::new(b"not a pe")).is_err());
        let mut bad_mz = good.clone();
        bad_mz[0] = b'X';
        assert!(find_overlay(&mut Cursor::new(&bad_mz)).is_err());

        // Bad PE signature.
        let mut bad_pe = good.clone();
        bad_pe[0x80] = b'X';
        assert!(find_overlay(&mut Cursor::new(&bad_pe)).is_err());

        // Unknown optional header magic.
        let mut bad_opt = good.clone();
        bad_opt[0x80 + 24] = 0xFF;
        assert!(find_overlay(&mut Cursor::new(&bad_opt)).is_err());

        // Truncated trailer and missing/corrupt trailer magic.
        assert!(find_overlay(&mut Cursor::new(&good[..stub.len() + 10])).is_err());
        let mut bad_magic = good.clone();
        *bad_magic.last_mut().unwrap() ^= 1;
        assert!(find_overlay(&mut Cursor::new(&bad_magic)).is_err());

        // Trailer offset pointing inside PE sections.
        let mut bad_off = good.clone();
        let t = bad_off.len() - 32;
        bad_off[t..t + 8].copy_from_slice(&0x100u64.to_le_bytes());
        assert!(find_overlay(&mut Cursor::new(&bad_off)).is_err());

        // Non-zero padding between payload and trailer.
        let mut padded = Vec::from(stub.as_slice());
        padded.extend_from_slice(&packed);
        padded.push(0x01);
        padded.extend_from_slice(&(stub.len() as u64).to_le_bytes());
        padded.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        padded.extend_from_slice(&total.to_le_bytes());
        padded.extend_from_slice(TRAILER_MAGIC);
        assert!(find_overlay(&mut Cursor::new(&padded)).is_err());

        // Trailing bytes appended after WIN_CERTIFICATE.
        let mut trailing = fake_sign(good.clone(), sec_dir, 64);
        trailing.push(0);
        assert!(find_overlay(&mut Cursor::new(&trailing)).is_err());

        // Certificate table overlapping PE sections or having zero size with non-zero offset.
        let mut overlap = fake_sign(good.clone(), sec_dir, 64);
        overlap[sec_dir..sec_dir + 4].copy_from_slice(&0x100u32.to_le_bytes());
        assert!(find_overlay(&mut Cursor::new(&overlap)).is_err());
        let mut half = good.clone();
        half[sec_dir..sec_dir + 4].copy_from_slice(&(good.len() as u32).to_le_bytes());
        assert!(find_overlay(&mut Cursor::new(&half)).is_err());

        // More than 7 zero bytes before WIN_CERTIFICATE.
        let mut over_padded = good;
        over_padded.extend_from_slice(&[0u8; 8]);
        let over_padded = fake_sign(over_padded, sec_dir, 64);
        assert!(find_overlay(&mut Cursor::new(&over_padded)).is_err());
    }
}
