use crate::bit_reader::{BitChunk, BitChunks, BitReader, BitWriter, bit_mask};
use crate::filter::png::{self, BytesPerPixel, RowFilter};
use crate::object::Dict;
use crate::object::dict::keys::{BITS_PER_COMPONENT, COLORS, COLUMNS, EARLY_CHANGE, PREDICTOR};
use alloc::vec;
use alloc::vec::Vec;

// Patched: BrotliDecode filter (PDF 2.0, ISO/TS 32001) with PNG/TIFF predictors.
pub(crate) mod brotli {
    use super::{PredictorParams, apply_predictor};
    use crate::object::Dict;
    use alloc::boxed::Box;
    use alloc::vec;
    use alloc::vec::Vec;
    use brotli_decompressor::{
        Allocator, BrotliDecompressStream, BrotliResult, BrotliState, SliceWrapper,
        SliceWrapperMut,
    };

    const CHUNK_SIZE: usize = 4096;

    struct VecBuf<T>(Box<[T]>);

    impl<T> Default for VecBuf<T> {
        fn default() -> Self {
            Self(Box::new([]))
        }
    }

    impl<T> SliceWrapper<T> for VecBuf<T> {
        fn slice(&self) -> &[T] {
            &self.0
        }
    }

    impl<T> SliceWrapperMut<T> for VecBuf<T> {
        fn slice_mut(&mut self) -> &mut [T] {
            &mut self.0
        }
    }

    #[derive(Default)]
    struct VecAlloc;

    impl<T: Clone + Default> Allocator<T> for VecAlloc {
        type AllocatedMemory = VecBuf<T>;

        fn alloc_cell(&mut self, len: usize) -> VecBuf<T> {
            VecBuf(vec![T::default(); len].into_boxed_slice())
        }

        fn free_cell(&mut self, _data: VecBuf<T>) {}
    }

    pub(crate) fn decode(data: &[u8], params: &Dict<'_>) -> Option<Vec<u8>> {
        let decoded = decompress(data)?;
        let params = PredictorParams::from_params(params);
        apply_predictor(decoded, &params)
    }

    fn decompress(data: &[u8]) -> Option<Vec<u8>> {
        // Strict RFC 7932 decoding (`large_window = false`): caps the window at 16 MiB
        // per ISO/TS 32001 and prevents giant ringbuffer allocations from crafted headers.
        let mut state = BrotliState::new_strict(VecAlloc, VecAlloc, VecAlloc);
        let max = crate::max_decoded_len();
        let mut out = Vec::new();
        let mut available_in = data.len();
        let mut input_offset = 0;
        let mut total_out = 0;
        let mut buf = vec![0_u8; CHUNK_SIZE];

        loop {
            let remaining = max.saturating_sub(out.len());
            if remaining == 0 {
                return Some(out);
            }
            let chunk_len = remaining.min(buf.len());
            let mut available_out = chunk_len;
            let mut output_offset = 0;
            let prev_in = input_offset;

            let result = BrotliDecompressStream(
                &mut available_in,
                &mut input_offset,
                data,
                &mut available_out,
                &mut output_offset,
                &mut buf[..chunk_len],
                &mut total_out,
                &mut state,
            );

            if output_offset > 0 {
                out.extend_from_slice(&buf[..output_offset]);
            }

            match result {
                BrotliResult::ResultSuccess => return Some(out),
                BrotliResult::NeedsMoreOutput => {
                    if out.len() >= max {
                        return Some(out);
                    }
                    if output_offset == 0 && input_offset == prev_in {
                        return None;
                    }
                }
                BrotliResult::NeedsMoreInput | BrotliResult::ResultFailure => return None,
            }
        }
    }
}

pub(crate) mod flate {
    use super::*;
    use crate::filter::lzw_flate::{PredictorParams, apply_predictor};
    use crate::object::Dict;

    #[cfg(feature = "unsafe")]
    pub(crate) fn decode(data: &[u8], params: &Dict<'_>) -> Option<Vec<u8>> {
        // The stream slice already implements BufRead. The Read adapters
        // would allocate a 32 KiB buffer and copy all the compressed bytes.
        use flate2::bufread::{DeflateDecoder, ZlibDecoder};
        use std::io::Read;

        // Patched: stop at the decode limit.
        fn zlib_stream(data: &[u8]) -> Option<Vec<u8>> {
            let mut decoder = ZlibDecoder::new(data).take(crate::max_decoded_len() as u64);
            let mut result = Vec::new();
            decoder.read_to_end(&mut result).ok().map(|_| result)
        }

        fn deflate_stream(data: &[u8]) -> Option<Vec<u8>> {
            let mut decoder = DeflateDecoder::new(data).take(crate::max_decoded_len() as u64);
            let mut result = Vec::new();
            decoder.read_to_end(&mut result).ok().map(|_| result)
        }

        let decoded = zlib_stream(data)
            .or_else(|| deflate_stream(data))
            .or_else(|| fallback::decode(data))?;
        let params = PredictorParams::from_params(params);
        apply_predictor(decoded, &params)
    }

    #[cfg(not(feature = "unsafe"))]
    pub(crate) fn decode(data: &[u8], params: &Dict<'_>) -> Option<Vec<u8>> {
        let decoded = fallback::decode(data)?;
        let params = PredictorParams::from_params(params);
        apply_predictor(decoded, &params)
    }

    #[cfg(all(
        feature = "unsafe",
        target_pointer_width = "64",
        not(target_arch = "wasm32")
    ))]
    // Speculate only on dynamic blocks. Each piece must end on the exact bit
    // where the next worker started; guessing a header inside a code or literal
    // cannot make it into the output. A symbol above 255 indexes the preceding
    // 32 KiB window. Copying symbols also propagates references through matches.
    pub(crate) mod parallel {
        std::thread_local! {
            pub(super) static CHECK: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
                const { std::cell::RefCell::new(None) };
        }
        use crate::PdfData;
        use std::collections::VecDeque;
        use std::io::Read;
        use std::ops::Range;
        use std::sync::{Arc, Mutex, mpsc};
        use std::thread;

        const WINDOW: usize = 1 << 15;
        // Schedule by input offset, never by untrusted image dimensions.
        // These are workspace sizes, not format limits: a block that does
        // not fit, or runs of highly compressed blocks, go to zlib-rs.
        const STEP: usize = 112 * 1024;
        const LOOK: usize = 40 * 1024;
        const USUAL: usize = 384 * 1024;
        const MAX: usize = 2 * 1024 * 1024;

        struct Bits<'a> {
            bytes: &'a [u8],
            pos: usize,
        }

        impl Bits<'_> {
            #[inline(always)]
            fn peek(&self) -> Option<u64> {
                let word = self.bytes.get(self.pos / 8..)?.first_chunk::<8>()?;
                Some(u64::from_le_bytes(*word) >> (self.pos % 8))
            }

            #[inline(always)]
            fn take(&mut self, n: usize) -> Option<usize> {
                let bits = self.peek()?;
                self.pos += n;
                Some(bits as usize & ((1 << n) - 1))
            }
        }

        // RFC 1951 canonical codes in wire order. Require a complete tree:
        // degenerate alphabets can use the normal reader. Double the previous
        // lookup table at each depth, then install codes of that length.
        // Entries pack the base value, extra-bit count and total bit count.
        fn table(
            lengths: &[u8],
            dst: &mut [u32],
            base: impl Fn(usize) -> (usize, usize),
        ) -> Option<usize> {
            let mut counts = [0usize; 16];
            for &len in lengths {
                counts[usize::from(len)] += 1;
            }
            let max = counts.iter().rposition(|&n| n != 0)?;
            let size = 1 << max;
            if max == 0 || size > dst.len() {
                return None;
            }
            let mut next = [0usize; 16];
            let mut code = 0;
            for i in 1..=max {
                code *= 2;
                next[i] = code;
                code += counts[i];
            }
            if code != size {
                return None;
            }
            let mut order = [0u16; 286];
            let mut starts = [0; 16];
            for n in 2..=max {
                starts[n] = starts[n - 1] + counts[n - 1];
            }
            for (i, &len) in lengths.iter().enumerate() {
                if len != 0 {
                    let pos = &mut starts[usize::from(len)];
                    order[*pos] = i as u16;
                    *pos += 1;
                }
            }
            let mut pos = 0;
            for n in 1..=max {
                let half = 1 << (n - 1);
                dst.copy_within(..half, half);
                for &sym in &order[pos..starts[n]] {
                    let (value, extra) = base(sym as usize);
                    let index = next[n].reverse_bits() >> (usize::BITS - n as u32);
                    next[n] += 1;
                    dst[index] = ((value << 16) | (extra << 8) | (n + extra)) as u32;
                }
                pos = starts[n];
            }
            Some(size - 1)
        }

        // Two-level Huffman tables keep the hot lit/dist lookups in L1D.
        // Bit 31 of a primary entry marks a pointer into the secondary area:
        // 0x8000_0000 | (sub_mask << 16) | sub_offset. All leaf values fit
        // below bit 31 (512 max for lit, 24577 for dist), so a leaf needs no
        // type tag and decodes without an extra branch on the fast path.
        const LIT_BITS: usize = 10;
        const LIT_MASK: usize = (1 << LIT_BITS) - 1;
        const LIT_TABLE: usize = 4096;
        const DIST_BITS: usize = 9;
        const DIST_MASK: usize = (1 << DIST_BITS) - 1;
        const DIST_TABLE: usize = 2048;

        // RFC 1951 canonical codes in wire order, split at root_bits.
        // Require a complete tree and return the number of entries used.
        fn table_2level(
            lengths: &[u8],
            dst: &mut [u32],
            base: impl Fn(usize) -> (usize, usize),
            root_bits: usize,
        ) -> Option<usize> {
            let root_size = 1 << root_bits;
            if dst.len() < root_size {
                return None;
            }
            let mut counts = [0usize; 16];
            for &len in lengths {
                counts[usize::from(len)] += 1;
            }
            let max = counts.iter().rposition(|&n| n != 0)?;
            let size = 1 << max;
            if max == 0 || max > 15 {
                return None;
            }
            let mut next = [0usize; 16];
            let mut code = 0;
            for i in 1..=max {
                code *= 2;
                next[i] = code;
                code += counts[i];
            }
            if code != size {
                return None;
            }
            let mut order = [0u16; 286];
            let mut starts = [0; 16];
            for n in 2..=max {
                starts[n] = starts[n - 1] + counts[n - 1];
            }
            for (i, &len) in lengths.iter().enumerate() {
                if len != 0 {
                    let pos = &mut starts[usize::from(len)];
                    order[*pos] = i as u16;
                    *pos += 1;
                }
            }
            let root_mask = root_size - 1;
            let mut sub_bits = [0u8; 1 << 10];
            if max > root_bits {
                let mut codes = next;
                let mut pos = 0;
                for n in 1..=max {
                    let end = starts[n];
                    if n > root_bits {
                        for _ in &order[pos..end] {
                            let index = codes[n].reverse_bits() >> (usize::BITS - n as u32);
                            codes[n] += 1;
                            let p = index & root_mask;
                            let need = (n - root_bits) as u8;
                            if need > sub_bits[p] {
                                sub_bits[p] = need;
                            }
                        }
                    } else {
                        codes[n] += end - pos;
                    }
                    pos = end;
                }
            }
            let mut total = root_size;
            for p in 0..root_size {
                let sb = sub_bits[p];
                if sb != 0 {
                    let len = 1usize << sb;
                    if total + len > dst.len() {
                        return None;
                    }
                    dst[p] = 0x8000_0000 | (((len - 1) as u32) << 16) | total as u32;
                    total += len;
                }
            }
            let mut pos = 0;
            for n in 1..=max {
                let end = starts[n];
                for &sym in &order[pos..end] {
                    let (value, extra) = base(sym as usize);
                    let entry = ((value << 16) | (extra << 8) | (n + extra)) as u32;
                    let index = next[n].reverse_bits() >> (usize::BITS - n as u32);
                    next[n] += 1;
                    if n <= root_bits {
                        let step = 1 << n;
                        let mut j = index;
                        while j < root_size {
                            dst[j] = entry;
                            j += step;
                        }
                    } else {
                        let p = index & root_mask;
                        let ptr = dst[p] as usize;
                        let off = ptr & 0xffff;
                        let sub_len = (ptr >> 16) & 0x7fff;
                        let stride = 1 << (n - root_bits);
                        let mut j = off + (index >> root_bits);
                        let end = off + sub_len + 1;
                        while j < end {
                            dst[j] = entry;
                            j += stride;
                        }
                    }
                }
                pos = end;
            }
            Some(total)
        }

        fn lengths(bits: &mut Bits<'_>, out: &mut [u8; 316]) -> Option<(usize, usize)> {
            let hlit = bits.take(5)? + 257;
            let hdist = bits.take(5)? + 1;
            let hclen = bits.take(4)? + 4;
            if hlit > 286 || hdist > 30 {
                return None;
            }
            let mut alphabet = [0u8; 19];
            for &i in &[
                16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
            ][..hclen]
            {
                alphabet[i] = bits.take(3)? as u8;
            }
            let mut codes = [0; 128];
            let mask = table(&alphabet, &mut codes, |i| (i, 0))?;
            let mut i = 0usize;
            let end = hlit + hdist;
            while i < end {
                let code = codes[bits.peek()? as usize & mask];
                bits.pos += (code & 255) as usize;
                let (value, count) = match code >> 16 {
                    16 => (out[i.checked_sub(1)?], 3 + bits.take(2)?),
                    17 => (0, 3 + bits.take(3)?),
                    18 => (0, 11 + bits.take(7)?),
                    n => (n as u8, 1),
                };
                out.get_mut(i..i + count)?.fill(value);
                i += count;
            }
            (i == end && out[256] != 0).then_some((hlit, end))
        }

        // Look for a full-window dynamic block. Test 48 bit positions at
        // once: BTYPE=10 and HDIST=29 (last distance code covers 32768).
        fn locate(data: &[u8]) -> Option<usize> {
            for at in (0..LOOK.min(data.len().saturating_sub(8))).step_by(6) {
                let v = u64::from_le_bytes(*data[at..].first_chunk::<8>()?);
                let mut candidates = !((v >> 1) | (v >> 9))
                    & (v >> 2)
                    & (v >> 8)
                    & (v >> 10)
                    & (v >> 11)
                    & (v >> 12)
                    & ((1 << 48) - 1);
                while candidates != 0 {
                    let bit = candidates.trailing_zeros() as usize;
                    candidates &= candidates - 1;
                    let pos = at * 8 + bit;
                    let mut b = Bits {
                        bytes: data,
                        pos: pos + 3,
                    };
                    let bits = b.peek()? >> 10;
                    let count = 4 + ((bits & 15) as usize);
                    let mut code = Bits {
                        bytes: data,
                        pos: pos + 17,
                    }
                    .peek()?;
                    // A complete code-length tree occupies all 128 leaves
                    // at depth seven. Reject most false starts before building it.
                    let mut left = 128i32;
                    for _ in 0..count {
                        let n = code & 7;
                        if n != 0 {
                            left -= 128 >> n;
                        }
                        code >>= 3;
                    }
                    if left != 0 {
                        continue;
                    }
                    let mut lens = [0; 316];
                    if let Some((n, end)) = lengths(&mut b, &mut lens) {
                        let complete = |ls: &[u8]| {
                            ls.iter()
                                .filter(|&&n| n != 0)
                                .map(|&n| 32768u32 >> n)
                                .sum::<u32>()
                                == 32768
                        };
                        if complete(&lens[..n]) && complete(&lens[n..end]) {
                            return Some(pos);
                        }
                    }
                }
            }
            None
        }

        type Overflow = Arc<Mutex<Vec<(Vec<u16>, Vec<u8>)>>>;

        struct Scratch {
            step: usize,
            capacity: usize,
            content: bool,
            input: Vec<u8>,
            symbols: Vec<u16>,
            lit: Vec<u32>,
            dist: Vec<u32>,
            window: Vec<u8>,
            tail: Vec<u8>,
            spare: Overflow,
            small: Option<(Vec<u16>, Vec<u8>)>,
        }

        // RFC 1951 §3.2.5: length codes get four bases per extra bit,
        // distances get two. Keep 0..=256 for literals and end-of-block;
        // a match of length three starts at table value 257.
        fn literal(i: usize) -> (usize, usize) {
            match i {
                0..=264 => (i, 0),
                285 => (256 + 258 - 2, 0),
                _ => {
                    let extra = (i - 261) / 4;
                    (257 + ((4 + ((i - 261) % 4)) << extra), extra)
                }
            }
        }

        fn distance(i: usize) -> (usize, usize) {
            if i < 4 {
                return (i + 1, 0);
            }
            let extra = i / 2 - 1;
            (1 + ((2 + i % 2) << extra), extra)
        }

        impl Scratch {
            fn new(spare: Overflow, step: usize, capacity: usize, content: bool) -> Self {
                let mut symbols = vec![0; WINDOW + capacity + 258];
                for (i, s) in symbols[..WINDOW].iter_mut().enumerate() {
                    *s = (i + 256) as u16;
                }
                Self {
                    step,
                    capacity,
                    content,
                    input: vec![0; step + LOOK + 16],
                    symbols,
                    lit: vec![0; LIT_TABLE],
                    dist: vec![0; DIST_TABLE],
                    window: alphabet(),
                    tail: vec![0; WINDOW],
                    spare,
                    small: None,
                }
            }

            #[inline(never)]
            fn expand(
                &mut self,
                source: &PdfData,
                range: Range<usize>,
                offset: usize,
                checkpoints: &mut VecDeque<(usize, usize)>,
            ) -> Option<Piece> {
                let n = (range.len() - offset).min(self.step + LOOK);
                let start = range.start + offset;
                // Borrow directly from the mapped/in-memory PDF when 16 lookahead bytes
                // follow; copy into the padded scratch buffer only at the tail of the file.
                let padded_end = start.checked_add(n).and_then(|e| e.checked_add(16));
                let bytes = if let Some(slice) = padded_end.and_then(|end| source.borrowed(start..end)) {
                    slice
                } else {
                    source
                        .reader(start..start + n)
                        .read_exact(&mut self.input[..n])
                        .ok()?;
                    &self.input[..n + 16]
                };
                let safe_bits = bytes.len().saturating_sub(16) * 8;
                let first = if offset == 0 {
                    16
                } else {
                    locate(&bytes[..n])?
                };
                let mut bits = Bits { bytes, pos: first };
                let mut written = WINDOW;
                checkpoints.clear();
                let mut entries = 0;
                loop {
                    let header = bits.take(3)?;
                    if header >> 1 != 2 {
                        return None;
                    }
                    let mut lens = [0; 316];
                    let (nl, end) = lengths(&mut bits, &mut lens)?;
                    let lm =
                        table_2level(&lens[..nl], &mut self.lit, literal, LIT_BITS)?;
                    let dm =
                        table_2level(&lens[nl..end], &mut self.dist, distance, DIST_BITS)?;
                    // An unproductive sequence of very long Huffman codes is
                    // cheaper to decode with the regular two-level tables.
                    entries += lm + dm + 2;
                    if entries > 2 * (n + written) {
                        return None;
                    }
                    // Keep upcoming bits in a register. A Huffman code and
                    // its extra bits use at most 20 bits; a length and
                    // distance pair uses at most 48. Padding aids lookahead
                    // only: verify the block end against n below.
                    let lit: &[u32; LIT_TABLE] = self.lit.as_slice().try_into().unwrap();
                    let dist: &[u32; DIST_TABLE] = self.dist.as_slice().try_into().unwrap();
                    let mut hold = bits.peek()?;
                    let mut pos = bits.pos;
                    let mut avail = 64 - (pos & 7);
                    'symbols: loop {
                        if written + 258 > self.symbols.len() {
                            if written >= WINDOW + MAX {
                                return None;
                            }
                            if self.content {
                                // Content mode has no shared overflow slots.
                                // Grow a rare piece up to MAX, then shrink it
                                // after the piece is resolved.
                                let limit = WINDOW + MAX + 258;
                                let size = self.symbols.len().saturating_mul(2).min(limit);
                                self.symbols.resize(size.max(written + 258), 0);
                            } else {
                                // Large runs can span many scanlines. Share overflow
                                // buffers across the pool, never wait for it while a
                                // preceding job might need this worker's window.
                                let (mut large, bytes) = self.spare.lock().ok()?.pop()?;
                                large[..written].copy_from_slice(&self.symbols[..written]);
                                self.small =
                                    Some((std::mem::replace(&mut self.symbols, large), bytes));
                            }
                        }
                        let sym_len = self.symbols.len();
                        let sym_ptr = self.symbols.as_mut_ptr();
                        let sym_limit = sym_len - 258;
                        let in_ptr = bytes.as_ptr();
                        let mut eob = false;
                        // The current 64-bit window sits in hold. Load the
                        // next eight bytes unconditionally on the fast path:
                        // two literals use at most 30 bits and a match at
                        // most 48, so neither needs a data-dependent refill.
                        // Only the final 16 bytes take the fallback below.
                        while pos < safe_bits && written <= sym_limit {
                            debug_assert!((pos >> 3) + 16 <= bytes.len());
                            debug_assert!(written + 258 <= sym_len);
                            let byte_pos = pos >> 3;
                            // SAFETY: pos < safe_bits = (bytes.len() - 16) * 8,
                            // so byte_pos + 16 <= bytes.len(); an unaligned read
                            // at byte_pos + 8 reads within the slice.
                            let ahead = u64::from_le(unsafe {
                                core::ptr::read_unaligned(in_ptr.add(byte_pos + 8) as *const u64)
                            });
                            debug_assert!(((hold as usize) & LIT_MASK) < LIT_TABLE);
                            let mut l =
                                unsafe { *lit.get_unchecked((hold as usize) & LIT_MASK) } as usize;
                            if l & 0x8000_0000 != 0 {
                                let off = l & 0xffff;
                                let mask = (l >> 16) & 0x7fff;
                                let index = off + (((hold >> LIT_BITS) as usize) & mask);
                                debug_assert!(index < LIT_TABLE);
                                l = unsafe { *lit.get_unchecked(index) } as usize;
                            }
                            let sym = l >> 16;
                            let lbits = l & 255;
                            if sym < 256 {
                                // SAFETY: written <= sym_limit = sym_len - 258,
                                // so written and written + 1 are in bounds.
                                unsafe { *sym_ptr.add(written) = sym as u16; }
                                written += 1;
                                let pos1 = pos + lbits;
                                let bits1 = hold >> lbits;
                                debug_assert!(((bits1 as usize) & LIT_MASK) < LIT_TABLE);
                                let mut l2 =
                                    unsafe { *lit.get_unchecked((bits1 as usize) & LIT_MASK) }
                                        as usize;
                                if l2 & 0x8000_0000 != 0 {
                                    let off = l2 & 0xffff;
                                    let mask = (l2 >> 16) & 0x7fff;
                                    let index = off + (((bits1 >> LIT_BITS) as usize) & mask);
                                    debug_assert!(index < LIT_TABLE);
                                    l2 = unsafe { *lit.get_unchecked(index) } as usize;
                                }
                                let sym2 = l2 >> 16;
                                let lbits2 = l2 & 255;
                                if sym2 < 256 {
                                    // SAFETY: written <= sym_len - 257 after the
                                    // increment above.
                                    unsafe { *sym_ptr.add(written) = sym2 as u16; }
                                    written += 1;
                                    let total = lbits + lbits2;
                                    pos = pos1 + lbits2;
                                    hold = (bits1 >> lbits2) | (ahead << (avail - total));
                                    avail = 64 - (pos & 7);
                                    continue;
                                }
                                pos = pos1;
                                hold = bits1 | (ahead << (avail - lbits));
                                avail = 64 - (pos & 7);
                                continue;
                            }
                            if sym == 256 {
                                bits.pos = pos + lbits;
                                eob = true;
                                break;
                            }
                            let extra = (l >> 8) & 255;
                            let len = sym - 254
                                + (((hold >> (lbits - extra)) & ((1 << extra) - 1)) as usize);
                            let bits1 = hold >> lbits;
                            debug_assert!(((bits1 as usize) & DIST_MASK) < DIST_TABLE);
                            let mut d =
                                unsafe { *dist.get_unchecked((bits1 as usize) & DIST_MASK) }
                                    as usize;
                            if d & 0x8000_0000 != 0 {
                                let off = d & 0xffff;
                                let mask = (d >> 16) & 0x7fff;
                                let index = off + (((bits1 >> DIST_BITS) as usize) & mask);
                                debug_assert!(index < DIST_TABLE);
                                d = unsafe { *dist.get_unchecked(index) } as usize;
                            }
                            let dbits = d & 255;
                            let de = (d >> 8) & 255;
                            let back =
                                (d >> 16) + (((bits1 >> (dbits - de)) & ((1 << de) - 1)) as usize);
                            let total = lbits + dbits;
                            pos += total;
                            hold = (bits1 >> dbits) | (ahead << (avail - total));
                            avail = 64 - (pos & 7);
                            if offset == 0 && back > written - WINDOW {
                                return None;
                            }
                            if back > written {
                                return None;
                            }
                            let from = written - back;
                            // At least 258 slots remain. Short non-repeating
                            // matches can copy fixed vectors and commit just len.
                            // Require the full vector distance so the copies never
                            // overlap and lower to inline loads/stores, not memmove.
                            let src = unsafe { sym_ptr.add(from) };
                            let dst = unsafe { sym_ptr.add(written) };
                            if len <= 8 && back >= 8 {
                                unsafe {
                                    core::ptr::copy_nonoverlapping(src, dst, 8);
                                }
                            } else if len <= 16 && back >= 16 {
                                unsafe {
                                    core::ptr::copy_nonoverlapping(src, dst, 16);
                                }
                            } else if len <= 32 && back >= 32 {
                                unsafe {
                                    core::ptr::copy_nonoverlapping(src, dst, 32);
                                }
                            } else if back >= len {
                                let mut k = 0;
                                while k + 8 <= len {
                                    unsafe {
                                        core::ptr::copy_nonoverlapping(
                                            src.add(k),
                                            dst.add(k),
                                            8,
                                        );
                                    }
                                    k += 8;
                                }
                                while k < len {
                                    unsafe {
                                        *dst.add(k) = *src.add(k);
                                    }
                                    k += 1;
                                }
                            } else {
                                for j in 0..len {
                                    unsafe {
                                        *dst.add(j) = *src.add(j);
                                    }
                                }
                            }
                            written += len;
                            continue;
                        }
                        if eob {
                            break 'symbols;
                        }
                        bits.pos = pos;
                        if written > sym_limit {
                            continue 'symbols;
                        }
                        // Last 16 bytes: fall back to a checked reload when
                        // fewer bits remain.
                        if avail < 20 {
                            hold = u64::from_le_bytes(
                                *bytes.get(pos >> 3..)?.first_chunk::<8>()?,
                            ) >> (pos & 7);
                            avail = 64 - (pos & 7);
                        }
                        let mut l = self.lit[(hold as usize) & LIT_MASK] as usize;
                        if l & 0x8000_0000 != 0 {
                            let off = l & 0xffff;
                            let mask = (l >> 16) & 0x7fff;
                            l = self.lit[off + (((hold >> LIT_BITS) as usize) & mask)] as usize;
                        }
                        let sym = l >> 16;
                        let lbits = l & 255;
                        if sym < 256 {
                            self.symbols[written] = sym as u16;
                            written += 1;
                            hold >>= lbits;
                            pos += lbits;
                            avail -= lbits;
                            continue 'symbols;
                        }
                        if sym == 256 {
                            bits.pos = pos + lbits;
                            break 'symbols;
                        }
                        let extra = (l >> 8) & 255;
                        let len = sym - 254
                            + (((hold >> (lbits - extra)) & ((1 << extra) - 1)) as usize);
                        hold >>= lbits;
                        pos += lbits;
                        avail -= lbits;
                        // A distance code and its extra bits use at most 28 bits.
                        if avail < 28 {
                            hold = u64::from_le_bytes(
                                *bytes.get(pos >> 3..)?.first_chunk::<8>()?,
                            ) >> (pos & 7);
                            avail = 64 - (pos & 7);
                        }
                        let mut d = self.dist[(hold as usize) & DIST_MASK] as usize;
                        if d & 0x8000_0000 != 0 {
                            let off = d & 0xffff;
                            let mask = (d >> 16) & 0x7fff;
                            d = self.dist[off + (((hold >> DIST_BITS) as usize) & mask)] as usize;
                        }
                        let dbits = d & 255;
                        let de = (d >> 8) & 255;
                        let back = (d >> 16)
                            + (((hold >> (dbits - de)) & ((1 << de) - 1)) as usize);
                        hold >>= dbits;
                        pos += dbits;
                        avail -= dbits;
                        if offset == 0 && back > written - WINDOW {
                            return None;
                        }
                        if back > written {
                            return None;
                        }
                        let from = written - back;
                        // At least 258 slots remain. Short non-repeating
                        // matches can copy fixed vectors and commit just len.
                        // Require the full vector distance so the copies never
                        // overlap and lower to inline loads/stores, not memmove.
                        let sym_ptr = self.symbols.as_mut_ptr();
                        let src = unsafe { sym_ptr.add(from) };
                        let dst = unsafe { sym_ptr.add(written) };
                        if len <= 8 && back >= 8 {
                            unsafe {
                                core::ptr::copy_nonoverlapping(src, dst, 8);
                            }
                        } else if len <= 16 && back >= 16 {
                            unsafe {
                                core::ptr::copy_nonoverlapping(src, dst, 16);
                            }
                        } else if len <= 32 && back >= 32 {
                            unsafe {
                                core::ptr::copy_nonoverlapping(src, dst, 32);
                            }
                        } else if back >= len {
                            let mut k = 0;
                            while k + 8 <= len {
                                unsafe {
                                    core::ptr::copy_nonoverlapping(src.add(k), dst.add(k), 8);
                                }
                                k += 8;
                            }
                            while k < len {
                                unsafe {
                                    *dst.add(k) = *src.add(k);
                                }
                                k += 1;
                            }
                        } else {
                            for j in 0..len {
                                unsafe {
                                    *dst.add(j) = *src.add(j);
                                }
                            }
                        }
                        written += len;
                        continue 'symbols;
                    }
                    if bits.pos > n * 8 {
                        return None;
                    }
                    checkpoints.push_back((written - WINDOW, offset + bits.pos / 8));
                    if header & 1 != 0 {
                        let trailer = bytes[..n].get(bits.pos.div_ceil(8)..)?.first_chunk::<4>()?;
                        return Some(Piece {
                            start: offset * 8 + first,
                            end: offset * 8 + bits.pos,
                            len: written - WINDOW,
                            trailer: Some(u32::from_be_bytes(*trailer)),
                            checkpoints: std::mem::take(checkpoints),
                        });
                    }
                    if bits.pos >= self.step * 8 && (bits.peek()? & 0x1f06) == 0x1d04 {
                        // A compressed offset alone says nothing about available
                        // history (there may be empty blocks). Don't seed the
                        // next worker until all 32 KiB are real decoded bytes.
                        if offset == 0 && written - WINDOW < WINDOW {
                            return None;
                        }
                        return Some(Piece {
                            start: offset * 8 + first,
                            end: offset * 8 + bits.pos,
                            len: written - WINDOW,
                            trailer: None,
                            checkpoints: std::mem::take(checkpoints),
                        });
                    }
                }
            }
        }

        struct Piece {
            start: usize,
            end: usize,
            len: usize,
            trailer: Option<u32>,
            checkpoints: VecDeque<(usize, usize)>,
        }

        // Independent Adler-32 contribution, starting with both sums zero.
        // 5552 bytes is the largest group safe for the running u32 sum.
        // Vector paths process 16 bytes per step, accumulating per-lane
        // totals and local weights, then combine them once per block.
        #[cfg(not(any(
            all(target_arch = "aarch64", target_endian = "little"),
            all(target_arch = "x86_64", target_endian = "little")
        )))]
        fn checksum(bytes: &[u8]) -> (u32, u32) {
            checksum_scalar(bytes)
        }

        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        fn checksum(bytes: &[u8]) -> (u32, u32) {
            // SAFETY: the callee enables NEON, which aarch64 provides.
            unsafe { checksum_neon(bytes) }
        }

        #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
        fn checksum(bytes: &[u8]) -> (u32, u32) {
            checksum_sse2(bytes)
        }

        #[cfg(any(
            test,
            not(any(
                all(target_arch = "aarch64", target_endian = "little"),
                all(target_arch = "x86_64", target_endian = "little")
            ))
        ))]
        fn checksum_scalar(bytes: &[u8]) -> (u32, u32) {
            let (mut a, mut b) = (0u32, 0u32);
            for block in bytes.chunks(5552) {
                let (groups, tail) = block.as_chunks::<32>();
                let mut sum = [0u16; 32];
                let mut weighted = [0u32; 32];
                for group in groups {
                    for i in 0..32 {
                        weighted[i] += u32::from(sum[i]);
                        sum[i] += u16::from(group[i]);
                    }
                }
                b += a * (groups.len() as u32 * 32);
                for i in 0..32 {
                    b += weighted[i] * 32 + u32::from(sum[i]) * (32 - i as u32);
                    a += u32::from(sum[i]);
                }
                for &v in tail {
                    a += u32::from(v);
                    b += a;
                }
                a %= 65521;
                b %= 65521;
            }
            (a, b)
        }

        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        #[target_feature(enable = "neon")]
        unsafe fn checksum_neon(bytes: &[u8]) -> (u32, u32) {
            use core::arch::aarch64::*;
            let (mut a, mut b) = (0u32, 0u32);
            unsafe {
                let weights_hi: [u8; 8] = [16, 15, 14, 13, 12, 11, 10, 9];
                let weights_lo: [u8; 8] = [8, 7, 6, 5, 4, 3, 2, 1];
                let w_hi = vld1_u8(weights_hi.as_ptr());
                let w_lo = vld1_u8(weights_lo.as_ptr());
                for block in bytes.chunks(5552) {
                    let chunks = block.len() / 16;
                    let mut prefix = vdupq_n_u32(0);
                    let mut weighted = vdupq_n_u32(0);
                    let mut local = vdupq_n_u32(0);
                    for chunk in block[..chunks * 16].chunks_exact(16) {
                        let v = vld1q_u8(chunk.as_ptr());
                        let quad = vpaddlq_u16(vpaddlq_u8(v));
                        weighted = vaddq_u32(weighted, prefix);
                        prefix = vaddq_u32(prefix, quad);
                        let prod = vaddq_u16(
                            vmull_u8(vget_low_u8(v), w_hi),
                            vmull_u8(vget_high_u8(v), w_lo),
                        );
                        local = vpadalq_u16(local, prod);
                    }
                    let s_chunks = vaddvq_u32(prefix);
                    let w_chunks = vaddvq_u32(weighted);
                    let l_chunks = vaddvq_u32(local);
                    let mut block_a = a + s_chunks;
                    let mut block_b =
                        b + (chunks as u32 * 16) * a + 16 * w_chunks + l_chunks;
                    for &v in &block[chunks * 16..] {
                        block_a += u32::from(v);
                        block_b += block_a;
                    }
                    a = block_a % 65521;
                    b = block_b % 65521;
                }
            }
            (a, b)
        }

        #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
        fn checksum_sse2(bytes: &[u8]) -> (u32, u32) {
            use core::arch::x86_64::*;
            let (mut a, mut b) = (0u32, 0u32);
            unsafe {
                let zero = _mm_setzero_si128();
                let w_lo = _mm_setr_epi16(16, 15, 14, 13, 12, 11, 10, 9);
                let w_hi = _mm_setr_epi16(8, 7, 6, 5, 4, 3, 2, 1);
                let ones = _mm_set1_epi16(1);
                for block in bytes.chunks(5552) {
                    let chunks = block.len() / 16;
                    let mut prefix = zero;
                    let mut weighted = zero;
                    let mut local = zero;
                    for chunk in block[..chunks * 16].chunks_exact(16) {
                        let v = _mm_loadu_si128(chunk.as_ptr().cast());
                        let sad = _mm_sad_epu8(v, zero);
                        weighted = _mm_add_epi64(weighted, prefix);
                        prefix = _mm_add_epi64(prefix, sad);
                        let prod = _mm_add_epi16(
                            _mm_mullo_epi16(_mm_unpacklo_epi8(v, zero), w_lo),
                            _mm_mullo_epi16(_mm_unpackhi_epi8(v, zero), w_hi),
                        );
                        local = _mm_add_epi32(local, _mm_madd_epi16(prod, ones));
                    }
                    let s_chunks = sum_u64x2(prefix) as u32;
                    let w_chunks = sum_u64x2(weighted) as u32;
                    let l_chunks = sum_u32x4(local);
                    let mut block_a = a + s_chunks;
                    let mut block_b =
                        b + (chunks as u32 * 16) * a + 16 * w_chunks + l_chunks;
                    for &v in &block[chunks * 16..] {
                        block_a += u32::from(v);
                        block_b += block_a;
                    }
                    a = block_a % 65521;
                    b = block_b % 65521;
                }
            }
            (a, b)
        }

        #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
        fn sum_u64x2(v: core::arch::x86_64::__m128i) -> u64 {
            use core::arch::x86_64::*;
            unsafe {
                let lo = _mm_cvtsi128_si64(v) as u64;
                let hi = _mm_cvtsi128_si64(_mm_unpackhi_epi64(v, v)) as u64;
                lo + hi
            }
        }

        #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
        fn sum_u32x4(v: core::arch::x86_64::__m128i) -> u32 {
            use core::arch::x86_64::*;
            unsafe {
                let lo = _mm_cvtsi128_si64(v) as u64;
                let hi = _mm_cvtsi128_si64(_mm_unpackhi_epi64(v, v)) as u64;
                (lo as u32) + ((lo >> 32) as u32) + (hi as u32) + ((hi >> 32) as u32)
            }
        }

        #[inline(never)]
        fn resolve(out: &mut [u8], symbols: &[u16], history: &[u8]) {
            let map: &[u8; 65536] = history.try_into().unwrap();
            let mut dc = out.chunks_exact_mut(8);
            let mut sc = symbols.chunks_exact(8);
            for (d, s) in (&mut dc).zip(&mut sc) {
                d[0] = map[usize::from(s[0])];
                d[1] = map[usize::from(s[1])];
                d[2] = map[usize::from(s[2])];
                d[3] = map[usize::from(s[3])];
                d[4] = map[usize::from(s[4])];
                d[5] = map[usize::from(s[5])];
                d[6] = map[usize::from(s[6])];
                d[7] = map[usize::from(s[7])];
            }
            for (d, &v) in dc.into_remainder().iter_mut().zip(sc.remainder()) {
                *d = map[usize::from(v)];
            }
        }

        #[inline(never)]
        fn resolve_extend(out: &mut Vec<u8>, symbols: &[u16], history: &[u8]) {
            let map: &[u8; 65536] = history.try_into().unwrap();
            let len = symbols.len();
            out.reserve(len);
            let old = out.len();
            let dst = &mut out.spare_capacity_mut()[..len];
            let mut i = 0;
            let n8 = len & !7;
            while i < n8 {
                let s = &symbols[i..i + 8];
                let d = &mut dst[i..i + 8];
                d[0].write(map[usize::from(s[0])]);
                d[1].write(map[usize::from(s[1])]);
                d[2].write(map[usize::from(s[2])]);
                d[3].write(map[usize::from(s[3])]);
                d[4].write(map[usize::from(s[4])]);
                d[5].write(map[usize::from(s[5])]);
                d[6].write(map[usize::from(s[6])]);
                d[7].write(map[usize::from(s[7])]);
                i += 8;
            }
            while i < len {
                dst[i].write(map[usize::from(symbols[i])]);
                i += 1;
            }
            // SAFETY: we reserved `len` bytes and initialized all `len` entries in `spare_capacity_mut()[..len]`.
            unsafe {
                out.set_len(old + len);
            }
        }

        // All u16 indices are safe, with literals mapping to themselves.
        // The following WINDOW entries are supplied by the preceding job.
        fn alphabet() -> Vec<u8> {
            let mut dict = vec![0; 65536];
            for (i, byte) in dict[..256].iter_mut().enumerate() {
                *byte = i as u8;
            }
            dict
        }

        struct History {
            end: usize,
            window: Vec<u8>,
        }

        struct Job {
            offset: usize,
            before: mpsc::Receiver<History>,
            after: mpsc::Sender<History>,
            result: mpsc::Sender<Output>,
            buf: Vec<u8>,
            checkpoints: VecDeque<(usize, usize)>,
        }

        struct Output {
            data: Vec<u8>,
            sum: (u32, u32),
            piece: Piece,
            spill: Option<(Vec<u16>, Vec<u8>)>,
        }

        impl Job {
            fn run(mut self, scratch: &mut Scratch, file: &PdfData, range: Range<usize>) -> Option<()> {
                let piece = scratch.expand(file, range, self.offset, &mut self.checkpoints)?;
                if let Some((_, bytes)) = &mut scratch.small {
                    std::mem::swap(bytes, &mut self.buf);
                }
                let symbols = &scratch.symbols[WINDOW..WINDOW + piece.len];
                // Only the last window is serial. Pass it down the chain
                // before resolving the rest of this job and its checksum.
                let History { end, window } = self.before.recv().ok()?;
                if end != piece.start {
                    return None;
                }
                let split = piece.len.saturating_sub(WINDOW);
                let count = piece.len.min(WINDOW);
                resolve(&mut scratch.tail[..count], &symbols[split..], &window);
                if piece.trailer.is_none() {
                    let mut next = std::mem::take(&mut scratch.window);
                    next[256..256 + WINDOW - count].copy_from_slice(&window[256 + count..256 + WINDOW]);
                    next[256 + WINDOW - count..256 + WINDOW].copy_from_slice(&scratch.tail[..count]);
                    self.after
                        .send(History {
                            end: piece.end,
                            window: next,
                        })
                        .ok()?;
                }
                self.buf.clear();
                self.buf.reserve(piece.len);
                resolve_extend(&mut self.buf, &symbols[..split], &window);
                self.buf.extend_from_slice(&scratch.tail[..count]);
                scratch.window = window;
                let sum = checksum(&self.buf);
                let spill = scratch
                    .small
                    .take()
                    .map(|(small, bytes)| (std::mem::replace(&mut scratch.symbols, small), bytes));
                let baseline = WINDOW + scratch.capacity + 258;
                if scratch.symbols.len() > WINDOW + MAX + 258 {
                    scratch.symbols.truncate(baseline);
                    scratch.symbols.shrink_to_fit();
                }
                let _ = self.result.send(Output {
                    data: self.buf,
                    sum,
                    piece,
                    spill,
                });
                Some(())
            }
        }

        // A fixed number of in-flight pieces, each with a one-shot result.
        // Jobs enter the shared queue in order, so a job can only wait on
        // one already running. Failure drops its window sender, waking its
        // successor; dropping the pool closes the queue and joins every worker.
        pub(crate) struct Pool {
            workers: Vec<thread::JoinHandle<()>>,
            spare: Overflow,
            jobs: Option<mpsc::Sender<Job>>,
            pending: VecDeque<mpsc::Receiver<Output>>,
            history: Option<mpsc::Receiver<History>>,
            next: usize,
            step: usize,
            length: usize,
            current: Option<Output>,
            used: usize,
            a: u32,
            b: u32,
            pub(super) consumed: usize,
            content: bool,
        }

        impl Drop for Pool {
            fn drop(&mut self) {
                self.jobs.take();
                self.pending.clear();
                self.history.take();
                for worker in self.workers.drain(..) {
                    let _ = worker.join();
                }
            }
        }

        impl Pool {
            pub(crate) fn content(file: &PdfData, range: Range<usize>) -> Option<Self> {
                // Only a 32 KiB zlib window with a valid check and no preset dictionary.
                if range.len() < 2 * 1024 * 1024 {
                    return None;
                }
                let head = file
                    .as_ref()
                    .get(range.start..range.start.checked_add(2)?)?;
                if head[0] != 0x78 || !matches!(head[1], 0x01 | 0x5e | 0x9c | 0xda) {
                    return None;
                }
                Self::new(file, range, true)
            }

            pub(super) fn image(
                file: &PdfData,
                range: Range<usize>,
            ) -> Option<(Self, std::rc::Rc<dyn Fn()>)> {
                let check = CHECK.with_borrow(Clone::clone)?;
                Some((Self::new(file, range, false)?, check))
            }

            fn new(file: &PdfData, range: Range<usize>, content: bool) -> Option<Self> {
                // Page operators usually expand to a few hundred KiB per
                // piece. Start small and grow only a rare piece that needs
                // more, then shrink the scratch back after resolving it.
                let (workers, step, capacity, overflow) = if content {
                    (8, STEP, 1024 * 1024, 0)
                } else {
                    (8, STEP, USUAL, 2)
                };
                if range.len() < step * 4 || *file.as_ref().get(range.start)? != 0x78 {
                    return None;
                }
                let threads = thread::available_parallelism()
                    .ok()?
                    .get()
                    .saturating_sub(1)
                    .min(workers);
                if threads < 2
                    || range.len() < step * threads * 2
                    || range.len().checked_mul(8).is_none()
                {
                    return None;
                }
                let (jobs, queue) = mpsc::channel::<Job>();
                let queue = Arc::new(Mutex::new(queue));
                let (start, history) = mpsc::channel();
                start
                    .send(History {
                        end: 16,
                        window: alphabet(),
                    })
                    .ok()?;
                let spare: Overflow = Arc::new(Mutex::new(
                    (0..overflow)
                        .map(|_| (vec![0; WINDOW + MAX + 258], Vec::with_capacity(MAX + 258)))
                        .collect(),
                ));
                let mut pool = Self {
                    spare: spare.clone(),
                    workers: Vec::new(),
                    jobs: Some(jobs),
                    pending: VecDeque::new(),
                    history: Some(history),
                    next: 0,
                    step,
                    length: range.len(),
                    current: None,
                    used: 0,
                    a: 1,
                    b: 0,
                    consumed: 2,
                    content,
                };

                for _ in 0..threads {
                    let spare = spare.clone();
                    let queue = queue.clone();
                    let file = file.clone();
                    let range = range.clone();
                    pool.workers.push(
                        thread::Builder::new()
                            .spawn(move || {
                                let mut scratch = Scratch::new(spare, step, capacity, content);
                                loop {
                                    let Ok(job) = queue.lock().unwrap().recv() else {
                                        break;
                                    };
                                    if job.run(&mut scratch, &file, range.clone()).is_none() {
                                        break;
                                    }
                                }
                            })
                            .ok()?,
                    );
                }
                let (inflight, initial) = if content {
                    (threads + 6, 640 * 1024)
                } else {
                    (threads + 2, capacity)
                };
                for _ in 0..inflight {
                    pool.schedule(Vec::with_capacity(initial), VecDeque::new())?;
                }
                Some(pool)
            }

            fn schedule(
                &mut self,
                buf: Vec<u8>,
                checkpoints: VecDeque<(usize, usize)>,
            ) -> Option<()> {
                if self.next >= self.length {
                    return Some(());
                }
                let (tx, rx) = mpsc::channel();
                let (result, ready) = mpsc::channel();
                if self.jobs
                    .as_ref()?
                    .send(Job {
                        offset: self.next,
                        before: self.history.replace(rx)?,
                        after: tx,
                        result,
                        buf,
                        checkpoints,
                    })
                    .is_err()
                {
                    // The final block can precede trailing bytes. Workers
                    // beyond it have already exited; still drain ready results.
                    self.next = self.length;
                    return Some(());
                }
                self.pending.push_back(ready);
                self.next += self.step;
                Some(())
            }

            fn advance(&mut self) -> Option<()> {
                if let Some(output) = self.current.take() {
                    let Output {
                        data,
                        piece,
                        spill,
                        ..
                    } = output;
                    let mut buf = if let Some((large, small)) = spill {
                        self.spare.lock().ok()?.push((large, data));
                        small
                    } else {
                        data
                    };
                    if self.content && buf.capacity() > MAX {
                        buf.clear();
                        buf.shrink_to(1024 * 1024);
                    }
                    self.schedule(buf, piece.checkpoints)?;
                }
                let output = self.pending.pop_front()?.recv().ok()?;
                self.b = (self.b + self.a * (output.data.len() % 65521) as u32 + output.sum.1) % 65521;
                self.a = (self.a + output.sum.0) % 65521;
                if let Some(trailer) = output.piece.trailer
                    && trailer != (self.b << 16 | self.a)
                {
                    return None;
                }
                self.used = 0;
                self.current = Some(output);
                Some(())
            }

            // A short read means a verified end of stream. None invalidates the
            // entire request, including any bytes copied before a failed seam.
            pub(crate) fn read(&mut self, mut out: &mut [u8]) -> Option<usize> {
                let requested = out.len();
                while !out.is_empty() {
                    if self
                        .current
                        .as_ref()
                        .is_none_or(|c| c.data.len() == self.used)
                    {
                        if self.current.as_ref().is_some_and(|c| c.piece.trailer.is_some()) {
                            break;
                        }
                        self.advance()?;
                    }
                    let current = self.current.as_mut()?;
                    let n = out.len().min(current.data.len() - self.used);
                    out[..n].copy_from_slice(&current.data[self.used..self.used + n]);
                    self.used += n;
                    out = &mut out[n..];
                    // Consume each boundary once, even for one-byte rows
                    // following a long sequence of empty blocks.
                    while let Some(&(end, pos)) = current.piece.checkpoints.front() {
                        if end >= self.used {
                            break;
                        }
                        self.consumed = pos;
                        current.piece.checkpoints.pop_front();
                    }
                }
                Some(requested - out.len())
            }
        }

        #[cfg(test)]
        mod tests {
            use super::{checksum, checksum_scalar};

            fn check(bytes: &[u8]) {
                assert_eq!(checksum(bytes), checksum_scalar(bytes));
            }

            #[test]
            fn checksum_matches_scalar() {
                check(&[]);
                for len in 0..=64 {
                    let data: Vec<u8> = (0..len)
                        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(len as u8))
                        .collect();
                    check(&data);
                }
                for len in [5551, 5552, 5553, 11104, 11105] {
                    let data: Vec<u8> = (0..len)
                        .map(|i| (i as u8).wrapping_mul(131).wrapping_add((i >> 8) as u8))
                        .collect();
                    check(&data);
                }
                let mut seed = 0x1234_5678u32;
                let mut random = Vec::with_capacity(256 * 1024);
                for _ in 0..256 * 1024 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    random.push(seed as u8);
                }
                check(&random);
                check(&vec![0xff; 256 * 1024]);
                check(&vec![0; 256 * 1024]);
            }
        }
    }

    // RFC 1951's largest expansion: a length/distance pair emits at most 258
    // bytes for at least two bits.
    const MAX_EXPANSION: u64 = 258 * 4;
    // Absolute ceiling for streamed rows past the ordinary decode limit, so a
    // crafted stream cannot ask for unbounded inflation work.
    const MAX_STREAMED_BYTES: u64 = 16 << 30;

    /// A replayable row source. A shading outlives its stream dictionary; retain
    /// the file and byte range rather than copying the (possibly very large) stream.
    #[cfg(feature = "unsafe")]
    #[derive(Debug)]
    pub struct FlateRows {
        file: crate::PdfData,
        range: core::ops::Range<usize>,
        stride: usize,
        predictor: Option<(BytesPerPixel, bool)>,
    }

    #[cfg(feature = "unsafe")]
    impl FlateRows {
        pub(crate) fn new(
            file: crate::PdfData,
            range: core::ops::Range<usize>,
            params: &Dict<'_>,
            stride: usize,
        ) -> Option<Self> {
            // Raw DEFLATE and damaged streams need the ordinary decoder's fallbacks.
            let &[cmf, flg] = file.as_ref().get(range.clone())?.first_chunk::<2>()?;
            if cmf & 15 != 8 || cmf >> 4 > 7 || flg & 32 != 0 || !u16::from_be_bytes([cmf, flg]).is_multiple_of(31) {
                return None;
            }
            if stride == 0 || stride > crate::max_decoded_len() || stride > range.len().saturating_mul(258 * 4) {
                return None;
            }
            let p = PredictorParams::from_params(params);
            let predictor = match p.predictor {
                1 => None,
                2 if p.bits_per_component == 8 => Some(false),
                10..=15 if matches!(p.bits_per_component, 1 | 2 | 4 | 8 | 16) => Some(true),
                _ => return None,
            };
            let predictor = if let Some(png) = predictor {
                if p.row_length_in_bytes()? != stride {
                    return None;
                }
                Some((BytesPerPixel::from_row_len(stride, p.bits_per_pixel().div_ceil(8))?, png))
            } else {
                None
            };
            Some(Self { file, range, stride, predictor })
        }

        fn raw_row_len(&self) -> u64 {
            self.stride as u64 + u64::from(matches!(self.predictor, Some((_, true))))
        }

        /// Reject impossible dimensions before planning a reduction. A DEFLATE
        /// length/distance pair emits at most 258 bytes for at least two bits,
        /// which bounds the work a stream can ask for by its compressed size.
        /// Past the ordinary decode limit, streaming is also capped at 64x the
        /// compressed stream (and an absolute ceiling) rather than retaining
        /// the inflated bytes.
        pub fn fits_image(&self, _width: u32, height: u32) -> bool {
            let bytes = self.raw_row_len().saturating_mul(u64::from(height));
            let input = self.range.len() as u64;
            if bytes > input.saturating_mul(MAX_EXPANSION) {
                return false;
            }
            bytes <= crate::max_decoded_len() as u64
                || bytes <= input.saturating_mul(64).min(MAX_STREAMED_BYTES)
        }

        /// Allow bounded speculative inflation during a synchronous image
        /// reduction. Opt in only on the rendering thread; nested scopes and
        /// cancellation restore the previous setting even on unwind.
        pub fn parallel_reduction<T>(_check: impl Fn() + 'static, run: impl FnOnce() -> T) -> T {
            #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
            let _reset = {
                struct Reset(Option<std::rc::Rc<dyn Fn()>>);
                impl Drop for Reset {
                    fn drop(&mut self) {
                        parallel::CHECK.replace(self.0.take());
                    }
                }
                Reset(parallel::CHECK.replace(Some(std::rc::Rc::new(_check))))
            };
            run()
        }

        /// Begin decoding at the first row.
        pub fn reader(&self) -> FlateReader<'_> {
            FlateReader {
                source: self,
                decoder: flate2::bufread::ZlibDecoder::new(self.file.reader(self.range.clone())),
                #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
                parallel: parallel::Pool::image(&self.file, self.range.clone()),
                emitted: 0,
                previous: Vec::new(),
                limit: crate::max_decoded_len() as u64,
            }
        }
    }

    /// A forward-only Flate decoder retaining at most one predictor row.
    #[cfg(feature = "unsafe")]
    pub struct FlateReader<'a> {
        source: &'a FlateRows,
        decoder: flate2::bufread::ZlibDecoder<Box<dyn std::io::BufRead + 'a>>,
        #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
        parallel: Option<(parallel::Pool, std::rc::Rc<dyn Fn()>)>,
        emitted: u64,
        previous: Vec<u8>,
        limit: u64,
    }

    #[cfg(feature = "unsafe")]
    impl FlateReader<'_> {
        /// Read one complete row within the usual stream limit.
        /// `false` is the end of the rows or the budget. On a format error,
        /// the caller can retry with the ordinary decoder's recovery paths.
        pub fn read_row(&mut self, row: &mut [u8]) -> std::io::Result<bool> {
            match self.read(row, false) {
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
                result => result,
            }
        }

        /// For immediate reduction only: past the ordinary stream budget allow
        /// bounded streaming while the inflated bytes stay within the DEFLATE
        /// expansion bound and the streamed work ceiling. Never retain these
        /// pixels.
        pub fn read_image_row(&mut self, row: &mut [u8], _width: u32) -> Option<()> {
            self.read(row, true).ok()?.then_some(())
        }

        fn unfilter(&mut self, tag: u8, row: &mut [u8]) {
            if let Some((bpp, png)) = self.source.predictor {
                if let Some(filter) = RowFilter::from_u8(tag) {
                    png::unfilter(filter, bpp, &self.previous, row);
                }
                if png {
                    self.previous.clear();
                    self.previous.extend_from_slice(row);
                }
            }
        }

        fn read(&mut self, row: &mut [u8], stream: bool) -> std::io::Result<bool> {
            use std::io::Read;
            let stride = self.source.stride;
            if row.len() != stride {
                return Ok(false);
            }
            let png = matches!(self.source.predictor, Some((_, true)));
            let raw_len = stride as u64 + u64::from(png);
            let input = self.source.range.len() as u64;
            let ceiling = input.saturating_mul(64).min(MAX_STREAMED_BYTES);
            let next_end = self.emitted.saturating_add(1).saturating_mul(raw_len);
            if !stream && next_end > self.limit {
                return Ok(false);
            }
            if stream && next_end > self.limit && next_end > ceiling {
                return Ok(false);
            }
            #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
            {
                // 0: replay through the serial decoder, 1: row ready, 2: end of stream.
                let mut outcome = 0u8;
                let mut tag_value = 1u8;
                let mut check = None;
                if let Some((pool, pool_check)) = self.parallel.as_mut() {
                    // Only complete blocks count towards the consumed bound. A
                    // single block can expand at most MAX_EXPANSION times before
                    // its checkpoint is seen, so allow that much slack around the
                    // consumed position; if still inconclusive or a seam fails to
                    // validate, replay through the usual decoder.
                    let within_work = !stream
                        || next_end <= self.limit
                        || next_end
                            <= (pool.consumed as u64)
                                .saturating_add(65536)
                                .saturating_mul(MAX_EXPANSION);
                    if within_work {
                        if png {
                            let mut tag = [0_u8];
                            match pool.read(&mut tag) {
                                Some(1) => {
                                    if pool.read(row) == Some(stride) {
                                        tag_value = tag[0];
                                        outcome = 1;
                                    }
                                }
                                Some(0) => outcome = 2,
                                Some(_) | None => {}
                            }
                        } else if pool.read(row) == Some(stride) {
                            outcome = 1;
                        }
                    }
                    if outcome != 1 && outcome != 2 {
                        check = Some(pool_check.clone());
                    }
                }
                match outcome {
                    1 => {
                        self.unfilter(tag_value, row);
                        self.emitted = self.emitted.saturating_add(1);
                        return Ok(true);
                    }
                    2 => return Ok(false),
                    _ => {
                        if let Some(check) = check {
                            self.parallel = None;
                            // Replay can span gigabytes. Reuse the caller's row,
                            // checking for cancellation at least as often as
                            // normal reduction.
                            let mut remaining = self.emitted.saturating_mul(raw_len);
                            while remaining != 0 {
                                check();
                                let n = remaining.min(stride as u64).min(64 * 1024) as usize;
                                self.decoder.read_exact(&mut row[..n])?;
                                remaining -= n as u64;
                            }
                        }
                    }
                }
            }
            let next_end = self.emitted.saturating_add(1).saturating_mul(raw_len);
            if next_end > self.limit {
                if !stream || next_end > ceiling {
                    return Ok(false);
                }
                let consumed = self
                    .decoder
                    .total_in()
                    .saturating_add(65536)
                    .saturating_mul(MAX_EXPANSION);
                if next_end > consumed {
                    return Ok(false);
                }
            }
            let mut tag = [1_u8]; // TIFF horizontal differencing is PNG Sub for 8-bit components.
            if png {
                self.decoder.read_exact(&mut tag)?;
            }
            self.decoder.read_exact(row)?;
            if self.source.predictor.is_some() {
                self.unfilter(tag[0], row);
            }
            self.emitted = self.emitted.saturating_add(1);
            Ok(true)
        }
    }

    /// Ported from <https://github.com/mozilla/pdf.js/blob/master/src/core/flate_stream.js>
    /// TODO: Rewrite this in idiomatic Rust.
    mod fallback {
        use alloc::vec;
        use alloc::vec::Vec;

        pub(crate) fn decode(data: &[u8]) -> Option<Vec<u8>> {
            flate_decode(data)
        }

        fn flate_decode(data: &[u8]) -> Option<Vec<u8>> {
            if data.len() >= 2 {
                let cmf = data[0];
                let flg = data[1];

                if (cmf & 0x0f) == 0x08
                    && ((cmf as u16) << 8 | flg as u16).is_multiple_of(31)
                    && (flg & 0x20) == 0
                {
                    let mut stream = FlateStream::new(&data[2..]);
                    return stream.decode();
                }
            }

            let mut stream = FlateStream::new(data);
            stream.decode()
        }

        struct FlateStream<'a> {
            data: &'a [u8],
            pos: usize,
            code_buf: u32,
            code_size: u8,
            output: Vec<u8>,
            eof: bool,
        }

        impl<'a> FlateStream<'a> {
            fn new(data: &'a [u8]) -> Self {
                FlateStream {
                    data,
                    pos: 0,
                    code_buf: 0,
                    code_size: 0,
                    output: Vec::new(),
                    eof: false,
                }
            }

            fn decode(&mut self) -> Option<Vec<u8>> {
                let max = crate::max_decoded_len();
                // Patched: stop at the decode limit.
                while !self.eof && self.pos < self.data.len() && self.output.len() < max {
                    self.read_block();
                }
                self.output.truncate(max);

                Some(core::mem::take(&mut self.output))
            }

            fn get_byte(&mut self) -> Option<u8> {
                if self.pos >= self.data.len() {
                    None
                } else {
                    let byte = self.data[self.pos];
                    self.pos += 1;
                    Some(byte)
                }
            }

            fn peek_byte(&self) -> Option<u8> {
                if self.pos >= self.data.len() {
                    None
                } else {
                    Some(self.data[self.pos])
                }
            }

            fn get_bytes(&mut self, n: usize) -> Vec<u8> {
                let end = (self.pos + n).min(self.data.len());
                let bytes = self.data[self.pos..end].to_vec();
                self.pos = end;
                bytes
            }

            fn get_bits(&mut self, bits: u8) -> Option<u32> {
                while self.code_size < bits {
                    let b = self.get_byte()?;
                    self.code_buf |= (b as u32) << self.code_size;
                    self.code_size += 8;
                }

                let result = self.code_buf & ((1 << bits) - 1);
                self.code_buf >>= bits;
                self.code_size -= bits;

                Some(result)
            }

            fn get_code(&mut self, table: &HuffmanTable) -> Option<u16> {
                let codes = &table.codes;
                let max_len = table.max_len;

                while self.code_size < max_len {
                    if let Some(b) = self.get_byte() {
                        self.code_buf |= (b as u32) << self.code_size;
                        self.code_size += 8;
                    } else {
                        // Premature end of stream
                        break;
                    }
                }

                let code = codes.get((self.code_buf & ((1 << max_len) - 1)) as usize)?;
                let code_len = (code >> 16) as u8;
                let code_val = code & 0xffff;

                if code_len < 1 || self.code_size < code_len {
                    return None;
                }

                self.code_buf >>= code_len;
                self.code_size -= code_len;

                Some(code_val as u16)
            }

            fn read_block(&mut self) {
                // Read block header
                let hdr = match self.get_bits(3) {
                    Some(h) => h,
                    None => {
                        self.eof = true;
                        return;
                    }
                };

                if (hdr & 1) != 0 {
                    self.eof = true;
                }

                let hdr = hdr >> 1;

                match hdr {
                    0 => self.read_uncompressed_block(),
                    1 => self.read_compressed_block(true),
                    2 => self.read_compressed_block(false),
                    _ => {
                        self.eof = true;
                    }
                }
            }

            fn read_uncompressed_block(&mut self) {
                // Skip any remaining bits in current byte
                self.code_buf = 0;
                self.code_size = 0;

                let len_low = match self.get_byte() {
                    Some(b) => b as u16,
                    None => {
                        self.eof = true;
                        return;
                    }
                };

                let len_high = match self.get_byte() {
                    Some(b) => b as u16,
                    None => {
                        self.eof = true;
                        return;
                    }
                };

                let block_len = len_low | (len_high << 8);

                let nlen_low = match self.get_byte() {
                    Some(b) => b as u16,
                    None => {
                        self.eof = true;
                        return;
                    }
                };

                let nlen_high = match self.get_byte() {
                    Some(b) => b as u16,
                    None => {
                        self.eof = true;
                        return;
                    }
                };

                let check = nlen_low | (nlen_high << 8);

                if check != !block_len && (block_len != 0 || check != 0) {
                    // Ignoring error for bad "empty" block
                }

                if block_len == 0 {
                    if self.peek_byte().is_none() {
                        self.eof = true;
                    }
                } else {
                    let block = self.get_bytes(block_len as usize);
                    self.output.extend_from_slice(&block);
                    if block.len() < block_len as usize {
                        self.eof = true;
                    }
                }
            }

            fn read_compressed_block(&mut self, fixed: bool) {
                let (lit_code_table, dist_code_table) = if fixed {
                    (get_fixed_lit_table(), get_fixed_dist_table())
                } else {
                    match self.read_dynamic_tables() {
                        Some(tables) => tables,
                        None => {
                            self.eof = true;
                            return;
                        }
                    }
                };

                loop {
                    let code1 = match self.get_code(&lit_code_table) {
                        Some(c) => c,
                        None => {
                            self.eof = true;
                            return;
                        }
                    };

                    if code1 < 256 {
                        self.output.push(code1 as u8);
                    } else if code1 == 256 {
                        return;
                    } else {
                        let code1 = code1 - 257;
                        let length_info = LENGTH_DECODE.get(code1 as usize).copied().unwrap_or(0);
                        let extra_bits = (length_info >> 16) as u8;
                        let mut length = (length_info & 0xffff) as usize;

                        if extra_bits > 0 {
                            if let Some(extra) = self.get_bits(extra_bits) {
                                length += extra as usize;
                            } else {
                                self.eof = true;
                                return;
                            }
                        }

                        let dist_code = match self.get_code(&dist_code_table) {
                            Some(c) => c,
                            None => {
                                self.eof = true;
                                return;
                            }
                        };

                        let dist_info = match DIST_DECODE.get(dist_code as usize) {
                            Some(&info) => info,
                            None => {
                                self.eof = true;
                                return;
                            }
                        };

                        let extra_bits = (dist_info >> 16) as u8;
                        let mut distance = (dist_info & 0xffff) as usize;

                        if extra_bits > 0 {
                            if let Some(extra) = self.get_bits(extra_bits) {
                                distance += extra as usize;
                            } else {
                                self.eof = true;
                                return;
                            }
                        }

                        // Copy from previous output
                        let start = self.output.len().wrapping_sub(distance);
                        for _ in 0..length {
                            if start < self.output.len() {
                                let byte = self.output[self.output.len() - distance];
                                self.output.push(byte);
                            }
                        }
                    }
                }
            }

            fn read_dynamic_tables(&mut self) -> Option<(HuffmanTable, HuffmanTable)> {
                let num_lit_codes = self.get_bits(5)? as usize + 257;
                let num_dist_codes = self.get_bits(5)? as usize + 1;
                let num_code_len_codes = self.get_bits(4)? as usize + 4;

                // Build code length code table
                let mut code_len_code_lengths = vec![0_u8; 19];
                for i in 0..num_code_len_codes {
                    code_len_code_lengths[CODE_LEN_CODE_MAP[i] as usize] = self.get_bits(3)? as u8;
                }

                let code_len_table = generate_huffman_table(&code_len_code_lengths);

                // Read code lengths
                let total_codes = num_lit_codes + num_dist_codes;
                let mut code_lengths = vec![0_u8; total_codes];
                let mut i = 0;

                while i < total_codes {
                    let code = self.get_code(&code_len_table)?;

                    match code {
                        0..=15 => {
                            code_lengths[i] = code as u8;
                            i += 1;
                        }
                        16 => {
                            // Repeat previous
                            let repeat_count = self.get_bits(2)? as usize + 3;
                            let prev = if i > 0 { code_lengths[i - 1] } else { 0 };
                            for _ in 0..repeat_count {
                                if i < total_codes {
                                    code_lengths[i] = prev;
                                    i += 1;
                                }
                            }
                        }
                        17 => {
                            // Repeat zero 3-10 times
                            let repeat_count = self.get_bits(3)? as usize + 3;
                            for _ in 0..repeat_count {
                                if i < total_codes {
                                    code_lengths[i] = 0;
                                    i += 1;
                                }
                            }
                        }
                        18 => {
                            // Repeat zero 11-138 times
                            let repeat_count = self.get_bits(7)? as usize + 11;
                            for _ in 0..repeat_count {
                                if i < total_codes {
                                    code_lengths[i] = 0;
                                    i += 1;
                                }
                            }
                        }
                        _ => return None,
                    }
                }

                let lit_table = generate_huffman_table(&code_lengths[..num_lit_codes]);
                let dist_table = generate_huffman_table(&code_lengths[num_lit_codes..]);

                Some((lit_table, dist_table))
            }
        }

        struct HuffmanTable {
            codes: Vec<u32>,
            max_len: u8,
        }

        fn generate_huffman_table(lengths: &[u8]) -> HuffmanTable {
            let _n = lengths.len();

            // Find max code length
            let max_len = lengths.iter().cloned().max().unwrap_or(0);

            if max_len == 0 {
                return HuffmanTable {
                    codes: vec![0; 1],
                    max_len: 1,
                };
            }

            // Build the table
            let size = 1 << max_len;
            let mut codes = vec![0_u32; size];

            let mut code = 0_u32;
            for len in 1..=max_len {
                for (val, &length) in lengths.iter().enumerate() {
                    if length == len {
                        // Bit-reverse the code
                        let mut code2 = 0_u32;
                        let mut t = code;
                        for _ in 0..len {
                            code2 = (code2 << 1) | (t & 1);
                            t >>= 1;
                        }

                        // Fill the table entries
                        let skip = 1 << len;
                        let mut i = code2 as usize;
                        while i < size {
                            codes[i] = ((len as u32) << 16) | (val as u32);
                            i += skip;
                        }
                        code += 1;
                    }
                }
                code <<= 1;
            }

            HuffmanTable { codes, max_len }
        }

        fn get_fixed_lit_table() -> HuffmanTable {
            HuffmanTable {
                codes: FIXED_LIT_CODE_TAB.to_vec(),
                max_len: 9,
            }
        }

        fn get_fixed_dist_table() -> HuffmanTable {
            HuffmanTable {
                codes: FIXED_DIST_CODE_TAB.to_vec(),
                max_len: 5,
            }
        }

        const CODE_LEN_CODE_MAP: [u8; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];

        const LENGTH_DECODE: [u32; 29] = [
            0x00003, 0x00004, 0x00005, 0x00006, 0x00007, 0x00008, 0x00009, 0x0000a, 0x1000b,
            0x1000d, 0x1000f, 0x10011, 0x20013, 0x20017, 0x2001b, 0x2001f, 0x30023, 0x3002b,
            0x30033, 0x3003b, 0x40043, 0x40053, 0x40063, 0x40073, 0x50083, 0x500a3, 0x500c3,
            0x500e3, 0x00102,
        ];

        const DIST_DECODE: [u32; 30] = [
            0x00001, 0x00002, 0x00003, 0x00004, 0x10005, 0x10007, 0x20009, 0x2000d, 0x30011,
            0x30019, 0x40021, 0x40031, 0x50041, 0x50061, 0x60081, 0x600c1, 0x70101, 0x70181,
            0x80201, 0x80301, 0x90401, 0x90601, 0xa0801, 0xa0c01, 0xb1001, 0xb1801, 0xc2001,
            0xc3001, 0xd4001, 0xd6001,
        ];

        const FIXED_LIT_CODE_TAB: [u32; 512] = [
            0x70100, 0x80050, 0x80010, 0x80118, 0x70110, 0x80070, 0x80030, 0x900c0, 0x70108,
            0x80060, 0x80020, 0x900a0, 0x80000, 0x80080, 0x80040, 0x900e0, 0x70104, 0x80058,
            0x80018, 0x90090, 0x70114, 0x80078, 0x80038, 0x900d0, 0x7010c, 0x80068, 0x80028,
            0x900b0, 0x80008, 0x80088, 0x80048, 0x900f0, 0x70102, 0x80054, 0x80014, 0x8011c,
            0x70112, 0x80074, 0x80034, 0x900c8, 0x7010a, 0x80064, 0x80024, 0x900a8, 0x80004,
            0x80084, 0x80044, 0x900e8, 0x70106, 0x8005c, 0x8001c, 0x90098, 0x70116, 0x8007c,
            0x8003c, 0x900d8, 0x7010e, 0x8006c, 0x8002c, 0x900b8, 0x8000c, 0x8008c, 0x8004c,
            0x900f8, 0x70101, 0x80052, 0x80012, 0x8011a, 0x70111, 0x80072, 0x80032, 0x900c4,
            0x70109, 0x80062, 0x80022, 0x900a4, 0x80002, 0x80082, 0x80042, 0x900e4, 0x70105,
            0x8005a, 0x8001a, 0x90094, 0x70115, 0x8007a, 0x8003a, 0x900d4, 0x7010d, 0x8006a,
            0x8002a, 0x900b4, 0x8000a, 0x8008a, 0x8004a, 0x900f4, 0x70103, 0x80056, 0x80016,
            0x8011e, 0x70113, 0x80076, 0x80036, 0x900cc, 0x7010b, 0x80066, 0x80026, 0x900ac,
            0x80006, 0x80086, 0x80046, 0x900ec, 0x70107, 0x8005e, 0x8001e, 0x9009c, 0x70117,
            0x8007e, 0x8003e, 0x900dc, 0x7010f, 0x8006e, 0x8002e, 0x900bc, 0x8000e, 0x8008e,
            0x8004e, 0x900fc, 0x70100, 0x80051, 0x80011, 0x80119, 0x70110, 0x80071, 0x80031,
            0x900c2, 0x70108, 0x80061, 0x80021, 0x900a2, 0x80001, 0x80081, 0x80041, 0x900e2,
            0x70104, 0x80059, 0x80019, 0x90092, 0x70114, 0x80079, 0x80039, 0x900d2, 0x7010c,
            0x80069, 0x80029, 0x900b2, 0x80009, 0x80089, 0x80049, 0x900f2, 0x70102, 0x80055,
            0x80015, 0x8011d, 0x70112, 0x80075, 0x80035, 0x900ca, 0x7010a, 0x80065, 0x80025,
            0x900aa, 0x80005, 0x80085, 0x80045, 0x900ea, 0x70106, 0x8005d, 0x8001d, 0x9009a,
            0x70116, 0x8007d, 0x8003d, 0x900da, 0x7010e, 0x8006d, 0x8002d, 0x900ba, 0x8000d,
            0x8008d, 0x8004d, 0x900fa, 0x70101, 0x80053, 0x80013, 0x8011b, 0x70111, 0x80073,
            0x80033, 0x900c6, 0x70109, 0x80063, 0x80023, 0x900a6, 0x80003, 0x80083, 0x80043,
            0x900e6, 0x70105, 0x8005b, 0x8001b, 0x90096, 0x70115, 0x8007b, 0x8003b, 0x900d6,
            0x7010d, 0x8006b, 0x8002b, 0x900b6, 0x8000b, 0x8008b, 0x8004b, 0x900f6, 0x70103,
            0x80057, 0x80017, 0x8011f, 0x70113, 0x80077, 0x80037, 0x900ce, 0x7010b, 0x80067,
            0x80027, 0x900ae, 0x80007, 0x80087, 0x80047, 0x900ee, 0x70107, 0x8005f, 0x8001f,
            0x9009e, 0x70117, 0x8007f, 0x8003f, 0x900de, 0x7010f, 0x8006f, 0x8002f, 0x900be,
            0x8000f, 0x8008f, 0x8004f, 0x900fe, 0x70100, 0x80050, 0x80010, 0x80118, 0x70110,
            0x80070, 0x80030, 0x900c1, 0x70108, 0x80060, 0x80020, 0x900a1, 0x80000, 0x80080,
            0x80040, 0x900e1, 0x70104, 0x80058, 0x80018, 0x90091, 0x70114, 0x80078, 0x80038,
            0x900d1, 0x7010c, 0x80068, 0x80028, 0x900b1, 0x80008, 0x80088, 0x80048, 0x900f1,
            0x70102, 0x80054, 0x80014, 0x8011c, 0x70112, 0x80074, 0x80034, 0x900c9, 0x7010a,
            0x80064, 0x80024, 0x900a9, 0x80004, 0x80084, 0x80044, 0x900e9, 0x70106, 0x8005c,
            0x8001c, 0x90099, 0x70116, 0x8007c, 0x8003c, 0x900d9, 0x7010e, 0x8006c, 0x8002c,
            0x900b9, 0x8000c, 0x8008c, 0x8004c, 0x900f9, 0x70101, 0x80052, 0x80012, 0x8011a,
            0x70111, 0x80072, 0x80032, 0x900c5, 0x70109, 0x80062, 0x80022, 0x900a5, 0x80002,
            0x80082, 0x80042, 0x900e5, 0x70105, 0x8005a, 0x8001a, 0x90095, 0x70115, 0x8007a,
            0x8003a, 0x900d5, 0x7010d, 0x8006a, 0x8002a, 0x900b5, 0x8000a, 0x8008a, 0x8004a,
            0x900f5, 0x70103, 0x80056, 0x80016, 0x8011e, 0x70113, 0x80076, 0x80036, 0x900cd,
            0x7010b, 0x80066, 0x80026, 0x900ad, 0x80006, 0x80086, 0x80046, 0x900ed, 0x70107,
            0x8005e, 0x8001e, 0x9009d, 0x70117, 0x8007e, 0x8003e, 0x900dd, 0x7010f, 0x8006e,
            0x8002e, 0x900bd, 0x8000e, 0x8008e, 0x8004e, 0x900fd, 0x70100, 0x80051, 0x80011,
            0x80119, 0x70110, 0x80071, 0x80031, 0x900c3, 0x70108, 0x80061, 0x80021, 0x900a3,
            0x80001, 0x80081, 0x80041, 0x900e3, 0x70104, 0x80059, 0x80019, 0x90093, 0x70114,
            0x80079, 0x80039, 0x900d3, 0x7010c, 0x80069, 0x80029, 0x900b3, 0x80009, 0x80089,
            0x80049, 0x900f3, 0x70102, 0x80055, 0x80015, 0x8011d, 0x70112, 0x80075, 0x80035,
            0x900cb, 0x7010a, 0x80065, 0x80025, 0x900ab, 0x80005, 0x80085, 0x80045, 0x900eb,
            0x70106, 0x8005d, 0x8001d, 0x9009b, 0x70116, 0x8007d, 0x8003d, 0x900db, 0x7010e,
            0x8006d, 0x8002d, 0x900bb, 0x8000d, 0x8008d, 0x8004d, 0x900fb, 0x70101, 0x80053,
            0x80013, 0x8011b, 0x70111, 0x80073, 0x80033, 0x900c7, 0x70109, 0x80063, 0x80023,
            0x900a7, 0x80003, 0x80083, 0x80043, 0x900e7, 0x70105, 0x8005b, 0x8001b, 0x90097,
            0x70115, 0x8007b, 0x8003b, 0x900d7, 0x7010d, 0x8006b, 0x8002b, 0x900b7, 0x8000b,
            0x8008b, 0x8004b, 0x900f7, 0x70103, 0x80057, 0x80017, 0x8011f, 0x70113, 0x80077,
            0x80037, 0x900cf, 0x7010b, 0x80067, 0x80027, 0x900af, 0x80007, 0x80087, 0x80047,
            0x900ef, 0x70107, 0x8005f, 0x8001f, 0x9009f, 0x70117, 0x8007f, 0x8003f, 0x900df,
            0x7010f, 0x8006f, 0x8002f, 0x900bf, 0x8000f, 0x8008f, 0x8004f, 0x900ff,
        ];

        const FIXED_DIST_CODE_TAB: [u32; 32] = [
            0x50000, 0x50010, 0x50008, 0x50018, 0x50004, 0x50014, 0x5000c, 0x5001c, 0x50002,
            0x50012, 0x5000a, 0x5001a, 0x50006, 0x50016, 0x5000e, 0x00000, 0x50001, 0x50011,
            0x50009, 0x50019, 0x50005, 0x50015, 0x5000d, 0x5001d, 0x50003, 0x50013, 0x5000b,
            0x5001b, 0x50007, 0x50017, 0x5000f, 0x00000,
        ];
    }
}

pub(crate) mod lzw {
    use crate::bit_reader::BitReader;
    use crate::filter::lzw_flate::{PredictorParams, apply_predictor};
    use crate::object::Dict;
    use alloc::vec;
    use alloc::vec::Vec;

    /// Decode a LZW-encoded stream.
    pub(crate) fn decode(data: &[u8], params: &Dict<'_>) -> Option<Vec<u8>> {
        let params = PredictorParams::from_params(params);

        let decoded = decode_impl(data, params.early_change)?;

        apply_predictor(decoded, &params)
    }

    const CLEAR_TABLE: usize = 256;
    const EOD: usize = 257;
    const MAX_ENTRIES: usize = 4096;
    const INITIAL_SIZE: u16 = 258;

    fn decode_impl(data: &[u8], early_change: bool) -> Option<Vec<u8>> {
        let mut table = Table::new(early_change);
        let mut bit_size = table.code_length();
        let mut reader = BitReader::new(data);
        let mut decoded = vec![];
        let mut prev = None;
        let max = crate::max_decoded_len();

        loop {
            // Patched: stop at the decode limit.
            if decoded.len() >= max {
                decoded.truncate(max);
                return Some(decoded);
            }
            let next = match reader.read(bit_size) {
                Some(code) => code as usize,
                None => {
                    return Some(decoded);
                }
            };

            match next {
                CLEAR_TABLE => {
                    table.clear();
                    prev = None;
                    bit_size = table.code_length();
                }
                EOD => return Some(decoded),
                new => {
                    if new > table.size() {
                        return None;
                    }

                    if new < table.size() {
                        let entry = table.get(new)?;
                        let first_byte = entry[0];
                        decoded.extend_from_slice(entry);

                        if let Some(prev_code) = prev {
                            table.register(prev_code, first_byte);
                        }
                    } else if new == table.size() && prev.is_some() {
                        let prev_code = prev.unwrap();
                        let prev_entry = table.get(prev_code)?;
                        let first_byte = prev_entry[0];

                        let new_entry = table.register(prev_code, first_byte)?;
                        decoded.extend_from_slice(new_entry);
                    } else {
                        return None;
                    }

                    bit_size = table.code_length();
                    prev = Some(new);
                }
            }
        }
    }

    struct Table {
        early_change: bool,
        entries: Vec<Option<Vec<u8>>>,
    }

    impl Table {
        fn new(early_change: bool) -> Self {
            let mut entries: Vec<_> = (0..=255).map(|b| Some(vec![b])).collect();

            // Clear table and EOD don't have any data.
            entries.push(None); // 256 = CLEAR_TABLE
            entries.push(None); // 257 = EOD

            Self {
                early_change,
                entries,
            }
        }

        fn push(&mut self, entry: Vec<u8>) -> Option<&[u8]> {
            if self.entries.len() >= MAX_ENTRIES {
                None
            } else {
                self.entries.push(Some(entry));
                self.entries.last()?.as_ref().map(|v| &**v)
            }
        }

        fn register(&mut self, prev: usize, new_byte: u8) -> Option<&[u8]> {
            let prev_entry = self.get(prev)?;

            let mut new_entry = Vec::with_capacity(prev_entry.len() + 1);
            new_entry.extend(prev_entry);
            new_entry.push(new_byte);
            self.push(new_entry)
        }

        fn get(&self, index: usize) -> Option<&[u8]> {
            self.entries.get(index)?.as_ref().map(|v| &**v)
        }

        fn clear(&mut self) {
            self.entries.truncate(INITIAL_SIZE as usize);
        }

        fn size(&self) -> usize {
            self.entries.len()
        }

        fn code_length(&self) -> u8 {
            const TEN: usize = 512;
            const ELEVEN: usize = 1024;
            const TWELVE: usize = 2048;

            let adjusted = self.entries.len() + (if self.early_change { 1 } else { 0 });

            if adjusted >= TWELVE {
                12
            } else if adjusted >= ELEVEN {
                11
            } else if adjusted >= TEN {
                10
            } else {
                9
            }
        }
    }
}

struct PredictorParams {
    predictor: u8,
    colors: u8,
    bits_per_component: u8,
    columns: usize,
    early_change: bool,
}

impl PredictorParams {
    // Patched: in `usize`, as `/Colors` times the bits per component overflowed a `u8`.
    fn bits_per_pixel(&self) -> usize {
        usize::from(self.bits_per_component) * usize::from(self.colors)
    }

    /// Patched: `None` for a row of no bytes (no columns or no colours), which rows were divided
    /// by, or one too long to count.
    fn row_length_in_bytes(&self) -> Option<usize> {
        let bits = self.columns.checked_mul(self.bits_per_pixel())?;
        Some(bits.div_ceil(8)).filter(|&len| len > 0)
    }
}

impl Default for PredictorParams {
    fn default() -> Self {
        Self {
            predictor: 1,
            colors: 1,
            bits_per_component: 8,
            columns: 1,
            early_change: true,
        }
    }
}

impl PredictorParams {
    fn from_params(dict: &Dict<'_>) -> Self {
        Self {
            predictor: dict.get(PREDICTOR).unwrap_or(1),
            colors: dict.get(COLORS).unwrap_or(1),
            bits_per_component: dict.get(BITS_PER_COMPONENT).unwrap_or(8),
            columns: dict.get(COLUMNS).unwrap_or(1),
            early_change: dict.get::<u8>(EARLY_CHANGE).map(|e| e != 0).unwrap_or(true),
        }
    }
}

fn apply_predictor(data: Vec<u8>, params: &PredictorParams) -> Option<Vec<u8>> {
    match params.predictor {
        1 => Some(data),
        i => {
            let is_png_predictor = i >= 10;

            let row_len = params.row_length_in_bytes()?;

            let total_row_len = if is_png_predictor {
                // + 1 Because each row must start with the predictor that is used for PNG predictors.
                row_len.checked_add(1)?
            } else {
                row_len
            };

            // Patched: bound predictor row and output allocations by the stream decode limit, and
            // skip allocating `zero_row` when the decoded data cannot fill a single row. Without
            // this, a 1-byte stream with huge `/Columns` (using e.g. `/BitsPerComponent 16` or
            // `/Colors 5` to miss the 8-bit fast path) allocates `vec![0; row_len]` straight from
            // the dictionary and aborts.
            let max = crate::max_decoded_len();
            if row_len > max {
                return None;
            }

            let num_rows = data.len() / total_row_len;
            let out_len = num_rows.checked_mul(row_len)?;
            if out_len > max {
                return None;
            }

            if !matches!(params.bits_per_component, 1 | 2 | 4 | 8 | 16) {
                return None;
            }

            let (bit_size, chunk_len) = if is_png_predictor {
                (8, params.bits_per_pixel().div_ceil(8))
            } else {
                (params.bits_per_component, params.colors as usize)
            };

            if bit_size == 8
                && let Some(tbpp) = BytesPerPixel::from_row_len(row_len, chunk_len)
            {
                return apply_predictor_8bit_png(
                    data,
                    i,
                    is_png_predictor,
                    row_len,
                    total_row_len,
                    num_rows,
                    tbpp,
                );
            }

            if num_rows == 0 {
                return Some(Vec::new());
            }

            let zero_row = vec![0; row_len];
            let mut prev_row = BitChunks::new(&zero_row, bit_size, chunk_len)?;
            let zero_col = BitChunk::new(0, chunk_len);
            let mut out = vec![0; out_len];
            let mut writer = BitWriter::new(&mut out, bit_size)?;

            for in_row in data.chunks_exact(total_row_len) {
                if is_png_predictor {
                    let predictor = in_row[0];
                    let in_data = &in_row[1..];
                    let in_data_chunks = BitChunks::new(in_data, bit_size, chunk_len)?;

                    match predictor {
                        1 => apply::<Sub>(
                            prev_row,
                            zero_col.clone(),
                            zero_col.clone(),
                            in_data_chunks,
                            &mut writer,
                            chunk_len,
                            bit_size,
                        )?,
                        2 => apply::<Up>(
                            prev_row,
                            zero_col.clone(),
                            zero_col.clone(),
                            in_data_chunks,
                            &mut writer,
                            chunk_len,
                            bit_size,
                        )?,
                        3 => apply::<Avg>(
                            prev_row,
                            zero_col.clone(),
                            zero_col.clone(),
                            in_data_chunks,
                            &mut writer,
                            chunk_len,
                            bit_size,
                        )?,
                        4 => apply::<Paeth>(
                            prev_row,
                            zero_col.clone(),
                            zero_col.clone(),
                            in_data_chunks,
                            &mut writer,
                            chunk_len,
                            bit_size,
                        )?,
                        _ => {
                            // Just copy the data.
                            let mut reader = BitReader::new(in_data);

                            while let Some(data) = reader.read(bit_size) {
                                writer.write(data);
                            }
                        }
                    }
                } else if i == 2 {
                    apply::<Sub>(
                        prev_row,
                        zero_col.clone(),
                        zero_col.clone(),
                        BitChunks::new(in_row, bit_size, chunk_len)?,
                        &mut writer,
                        chunk_len,
                        bit_size,
                    );
                } else {
                    return None;
                }

                let (data, new_writer) = writer.split_off();
                writer = new_writer;
                prev_row = BitChunks::new(data, bit_size, chunk_len)?;
            }

            Some(out)
        }
    }
}

fn apply_predictor_8bit_png(
    mut data: Vec<u8>,
    predictor: u8,
    is_png_predictor: bool,
    row_len: usize,
    total_row_len: usize,
    num_rows: usize,
    tbpp: BytesPerPixel,
) -> Option<Vec<u8>> {
    if row_len == 0 || total_row_len == 0 {
        return None;
    }

    let out_len = num_rows * row_len;

    for row_idx in 0..num_rows {
        let src_start = row_idx * total_row_len;
        let dst_start = row_idx * row_len;

        if is_png_predictor {
            let predictor = data[src_start];
            data.copy_within(src_start + 1..src_start + 1 + row_len, dst_start);

            let (done, rest) = data.split_at_mut(dst_start);
            let prev_row = if let Some(prev_start) = done.len().checked_sub(row_len) {
                &done[prev_start..]
            } else {
                &[]
            };
            let row = &mut rest[..row_len];

            if let Some(filter) = RowFilter::from_u8(predictor) {
                png::unfilter(filter, tbpp, prev_row, row);
            }
        } else if predictor == 2 {
            let (done, rest) = data.split_at_mut(dst_start);
            let prev_row = if let Some(prev_start) = done.len().checked_sub(row_len) {
                &done[prev_start..]
            } else {
                &[]
            };
            let row = &mut rest[..row_len];
            png::unfilter(RowFilter::Sub, tbpp, prev_row, row);
        } else {
            return None;
        }
    }

    data.truncate(out_len);

    Some(data)
}

fn apply<'a, T: Predictor>(
    prev_row: BitChunks<'a>,
    mut prev_col: BitChunk,
    mut top_left: BitChunk,
    cur_row: BitChunks<'a>,
    writer: &mut BitWriter<'a>,
    chunk_len: usize,
    bit_size: u8,
) -> Option<()> {
    for (cur_row, prev_row) in cur_row.zip(prev_row) {
        let old_pos = writer.cur_pos();

        for (((cur_row, prev_row), prev_col), top_left) in cur_row
            .iter()
            .zip(prev_row.iter())
            .zip(prev_col.iter())
            .zip(top_left.iter())
        {
            // Note that the wrapping behavior when adding inside the predictors is dependent on the
            // bit size, so it wouldn't be triggered for bits per component < 16. So we mask out
            // the bytes manually, which is equivalent to a wrapping add.
            writer.write(
                T::predict(cur_row, prev_row, prev_col, top_left) as u32 & bit_mask(bit_size),
            );
        }

        prev_col = {
            let out_data = writer.get_data();
            let mut reader = BitReader::new_with(out_data, old_pos);
            BitChunk::from_reader(&mut reader, bit_size, chunk_len).unwrap()
        };

        top_left = prev_row;
    }

    Some(())
}

trait Predictor {
    fn predict(cur_row: u16, prev_row: u16, prev_col: u16, top_left: u16) -> u16;
}

struct Sub;
impl Predictor for Sub {
    fn predict(cur_row: u16, _: u16, prev_col: u16, _: u16) -> u16 {
        cur_row.wrapping_add(prev_col)
    }
}

struct Up;
impl Predictor for Up {
    fn predict(cur_row: u16, prev_row: u16, _: u16, _: u16) -> u16 {
        cur_row.wrapping_add(prev_row)
    }
}

struct Avg;
impl Predictor for Avg {
    fn predict(cur_row: u16, prev_row: u16, prev_col: u16, _: u16) -> u16 {
        cur_row.wrapping_add(((prev_col as u32 + prev_row as u32) / 2) as u16)
    }
}

struct Paeth;
impl Predictor for Paeth {
    fn predict(cur_row: u16, prev_row: u16, prev_col: u16, top_left: u16) -> u16 {
        fn paeth(a: u16, b: u16, c: u16) -> u16 {
            let a = a as i32;
            let b = b as i32;
            let c = c as i32;

            let p = a + b - c;
            let pa = (p - a).abs();
            let pb = (p - b).abs();
            let pc = (p - c).abs();

            if pa <= pb && pa <= pc {
                a as u16
            } else if pb <= pc {
                b as u16
            } else {
                c as u16
            }
        }

        cur_row.wrapping_add(paeth(prev_col, prev_row, top_left))
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::filter::lzw_flate::{PredictorParams, apply_predictor, flate, lzw};
    use crate::object::Dict;

    #[test]
    fn decode_lzw() {
        let input = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        let decoded = lzw::decode(&input, &Dict::default()).unwrap();

        assert_eq!(decoded, vec![45, 45, 45, 45, 45, 65, 45, 45, 45, 66]);
    }

    #[test]
    fn decode_flate_zlib() {
        let input = [
            0x78, 0x9c, 0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x7, 0x0, 0x5, 0x8c, 0x1, 0xf5,
        ];

        let decoded = flate::decode(&input, &Dict::default()).unwrap();
        assert_eq!(decoded, b"Hello");
    }

    #[test]
    fn decode_flate() {
        let input = [0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x7, 0x0];

        let decoded = flate::decode(&input, &Dict::default()).unwrap();
        assert_eq!(decoded, b"Hello");
    }
    
    fn predictor_expected() -> Vec<u8> {
        vec![
            // Row 1
            127, 127, 127, 125, 129, 127, 123, 130, 128, 
            // Row 2
            128, 129, 126, 126, 132, 124, 121, 127, 126, 
            // Row 3
            131, 130, 122, 133, 129, 128, 127, 100, 126,
        ]
    }

    fn predictor_test(predictor: u8, input: &[u8]) {
        let params = PredictorParams {
            predictor,
            colors: 3,
            bits_per_component: 8,
            columns: 3,
            early_change: false,
        };

        let expected = predictor_expected();
        let out = apply_predictor(input.to_vec(), &params).unwrap();

        assert_eq!(expected, out);
    }

    #[test]
    fn predictor_sub() {
        predictor_test(
            11,
            &[
                // Row 1
                1, 127, 127, 127, 254, 2, 0, 254, 1, 1, 
                // Row 2
                1, 128, 129, 126, 254, 3, 254, 251, 251, 2, 
                // Row 3
                1, 131, 130, 122, 2, 255, 6, 250, 227, 254,
            ],
        );
    }

    #[test]
    fn predictor_up() {
        predictor_test(
            12,
            &[
                // Row 1
                2, 127, 127, 127, 125, 129, 127, 123, 130, 128, 
                // Row 2
                2, 1, 2, 255, 1, 3, 253, 254, 253, 254, 
                // Row 3
                2, 3, 1, 252, 7, 253, 4, 6, 229, 0,
            ],
        );
    }

    #[test]
    fn predictor_avg() {
        predictor_test(
            13,
            &[
                // Row 1
                3, 127, 127, 127, 62, 66, 64, 61, 66, 65, 
                // Row 2
                3, 65, 66, 63, 0, 3, 254, 253, 252, 0, 
                // Row 3
                3, 67, 66, 59, 5, 254, 5, 0, 228, 255,
            ],
        );
    }

    #[test]
    fn predictor_paeth() {
        predictor_test(
            14,
            &[
                // Row 1
                4, 127, 127, 127, 254, 2, 0, 254, 1, 1, 
                // Row 2
                4, 1, 2, 255, 1, 3, 254, 254, 251, 2, 
                // Row 3
                4, 3, 1, 252, 5, 253, 6, 1, 229, 254,
            ],
        );
    }
}
