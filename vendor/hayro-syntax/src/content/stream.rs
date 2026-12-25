//! Sequential access to large page contents, without populating the page cache.

use crate::{
    Filter, PdfData,
    object::{Array, Stream},
    page::Page,
};
use alloc::vec::Vec;
use core::ops::Range;
use std::io::Read;

/// Decode work unit. Hold only a few blocks, even when a page is made
/// up of hundreds of megabytes of operators.
pub const BLOCK_SIZE: usize = 4 * 1024 * 1024;

/// Grow an owned block buffer so that its prefix and filled range exist
/// without touching bytes that are already long enough.
fn reserve_prefix(buf: &mut Vec<u8>, prefix: usize, len: usize) {
    let needed = prefix + len;
    if buf.len() < needed {
        buf.resize(needed, 0);
    }
}

/// A list of unencrypted, file-backed content ranges. The reader is created
/// where inflation runs, so neither the page nor a borrowed decoder has to
/// cross threads.
pub struct Contents {
    file: PdfData,
    parts: Vec<(Range<usize>, bool)>,
    limit: usize,
}

impl Contents {
    /// Use the regular decoder for predictors, encryption and filter chains.
    /// The size test only selects a pipeline; it never limits the page.
    pub fn for_page(page: &Page<'_>, threshold: usize) -> Option<Self> {
        let file = page.xref().file_data()?;
        if file.as_ref().len() < threshold {
            return None;
        }
        let mut parts = Vec::new();
        let mut size = 0usize;
        let mut add = |stream: Stream<'_>| {
            let dict = stream.dict();
            if dict.ctx().xref().needs_decryption(dict.ctx())
                || dict.contains_key(b"F")
                || dict.contains_key(b"DP")
                || dict.contains_key(b"DecodeParms")
            {
                return None;
            }
            let compressed = match stream.filters().as_slice() {
                [] if !dict.contains_key(b"Filter") => false,
                [Filter::FlateDecode] => true,
                _ => return None,
            };
            let bytes = stream.raw_data();
            let start = (bytes.as_ptr() as usize).checked_sub(file.as_ref().as_ptr() as usize)?;
            let range = start..start.checked_add(bytes.len())?;
            file.as_ref().get(range.clone())?;
            size = size.checked_add(range.len())?;
            parts.push((range, compressed));
            Some(())
        };
        if let Some(stream) = page.raw().get::<Stream<'_>>(b"Contents") {
            add(stream)?;
        } else {
            let array = page.raw().get::<Array<'_>>(b"Contents")?;
            for item in array.raw_iter() {
                add(item.resolve(page.raw().ctx())?.into_stream()?)?;
            }
        }
        (size >= threshold).then(|| Self {
            file: file.clone(),
            parts,
            limit: crate::max_decoded_len(),
        })
    }

    /// Feed blocks in stream order, including the separating space between
    /// array members. Return false on damaged input so the caller can discard
    /// its speculative output and retry with ordinary stream recovery.
    pub fn read(&self, consume: impl FnMut(&[u8]) -> bool) -> bool {
        self.read_impl(false, consume)
    }

    /// Like read, with bounded Deflate workers for large streams. Empty slices
    /// are cancellation checkpoints during serial replay, not end of input.
    pub fn read_parallel(&self, consume: impl FnMut(&[u8]) -> bool) -> bool {
        self.read_impl(true, consume)
    }

    fn read_impl(&self, parallel: bool, mut consume: impl FnMut(&[u8]) -> bool) -> bool {
        #[cfg(not(all(target_pointer_width = "64", not(target_arch = "wasm32"))))]
        let _ = parallel;
        let mut buf = alloc::vec![0; BLOCK_SIZE];
        'parts: for (index, (range, compressed)) in self.parts.iter().enumerate() {
            if index != 0 && !consume(b" ") {
                return false;
            }
            let input = self.file.reader(range.clone());
            let mut reader: Box<dyn Read + '_> = if *compressed {
                Box::new(flate2::bufread::ZlibDecoder::new(input).take(self.limit as u64))
            } else {
                Box::new(input)
            };
            #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
            if parallel
                && *compressed
                && let Some(mut pool) = crate::filter::FlatePool::content(&self.file, range.clone())
            {
                let mut emitted = 0;
                while emitted < self.limit {
                    let n = buf.len().min(self.limit - emitted);
                    let Some(count) = pool.read(&mut buf[..n]) else {
                        // Replay only complete blocks already delivered. A failed
                        // partial read is overwritten by the serial decoder.
                        drop(pool);
                        while emitted > 0 {
                            let skip = buf.len().min(emitted);
                            if !consume(&[]) || reader.read_exact(&mut buf[..skip]).is_err() {
                                return false;
                            }
                            emitted -= skip;
                        }
                        break;
                    };
                    if count != 0 && !consume(&buf[..count]) {
                        return false;
                    }
                    emitted += count;
                    if count < n || emitted == self.limit {
                        continue 'parts;
                    }
                }
            }
            let mut filled = 0;
            loop {
                match reader.read(&mut buf[filled..]) {
                    Ok(0) => {
                        if filled > 0 && !consume(&buf[..filled]) {
                            return false;
                        }
                        continue 'parts;
                    }
                    Ok(n) => {
                        filled += n;
                        if filled == buf.len() {
                            if !consume(&buf) {
                                return false;
                            }
                            filled = 0;
                        }
                    }
                    Err(_) => return false,
                }
            }
        }
        true
    }

    /// Like read, but transfers an owned buffer per block instead of copying
    /// into a shared slice. The decoded bytes are in `buf[prefix..prefix + filled]`;
    /// `filled == 0` is a cancellation checkpoint during replay and
    /// `filled == 1` with `buf[prefix] == b' '` is an array separator.
    pub fn read_blocks(
        &self,
        parallel: bool,
        prefix: usize,
        mut alloc: impl FnMut() -> Vec<u8>,
        mut consume: impl FnMut(Vec<u8>, usize) -> bool,
    ) -> bool {
        #[cfg(not(all(target_pointer_width = "64", not(target_arch = "wasm32"))))]
        let _ = parallel;
        'parts: for (index, (range, compressed)) in self.parts.iter().enumerate() {
            if index != 0 {
                let mut buf = alloc();
                reserve_prefix(&mut buf, prefix, 1);
                buf[prefix] = b' ';
                if !consume(buf, 1) {
                    return false;
                }
            }
            let input = self.file.reader(range.clone());
            let mut reader: Box<dyn Read + '_> = if *compressed {
                Box::new(flate2::bufread::ZlibDecoder::new(input).take(self.limit as u64))
            } else {
                Box::new(input)
            };
            #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
            if parallel
                && *compressed
                && let Some(mut pool) = crate::filter::FlatePool::content(&self.file, range.clone())
            {
                let mut emitted = 0;
                while emitted < self.limit {
                    let n = BLOCK_SIZE.min(self.limit - emitted);
                    let mut buf = alloc();
                    reserve_prefix(&mut buf, prefix, n);
                    let Some(count) = pool.read(&mut buf[prefix..prefix + n]) else {
                        // Replay only complete blocks already delivered. A failed
                        // partial read is overwritten by the serial decoder.
                        drop(pool);
                        reserve_prefix(&mut buf, prefix, BLOCK_SIZE.min(emitted));
                        while emitted > 0 {
                            let skip = BLOCK_SIZE.min(emitted);
                            if !consume(Vec::new(), 0)
                                || reader
                                    .read_exact(&mut buf[prefix..prefix + skip])
                                    .is_err()
                            {
                                return false;
                            }
                            emitted -= skip;
                        }
                        break;
                    };
                    if count != 0 && !consume(buf, count) {
                        return false;
                    }
                    emitted += count;
                    if count < n || emitted == self.limit {
                        continue 'parts;
                    }
                }
            }
            let mut buf = alloc();
            reserve_prefix(&mut buf, prefix, BLOCK_SIZE);
            let mut filled = 0;
            loop {
                match reader.read(&mut buf[prefix + filled..prefix + BLOCK_SIZE]) {
                    Ok(0) => {
                        if filled > 0 && !consume(buf, filled) {
                            return false;
                        }
                        continue 'parts;
                    }
                    Ok(n) => {
                        filled += n;
                        if filled == BLOCK_SIZE {
                            if !consume(buf, filled) {
                                return false;
                            }
                            buf = alloc();
                            reserve_prefix(&mut buf, prefix, BLOCK_SIZE);
                            filled = 0;
                        }
                    }
                    Err(_) => return false,
                }
            }
        }
        true
    }
}
