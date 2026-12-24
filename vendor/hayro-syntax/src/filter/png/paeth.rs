//! Taken from the png crate, see <https://github.com/image-rs/image-png/blob/master/src/filter/paeth.rs>

use super::BytesPerPixel;

// This code path is used on non-x86_64 architectures but we allow dead code
// for the test module to be able to access it.
#[allow(dead_code)]
pub(super) fn filter_paeth(a: u8, b: u8, c: u8) -> u8 {
    // On ARM this algorithm performs much better than the one above adapted from stb,
    // and this is the better-studied algorithm we've always used here,
    // so we default to it on all non-x86 platforms.
    let pa = (i16::from(b) - i16::from(c)).abs();
    let pb = (i16::from(a) - i16::from(c)).abs();
    let pc = ((i16::from(a) - i16::from(c)) + (i16::from(b) - i16::from(c))).abs();

    let mut out = a;
    let mut min = pa;

    if pb < min {
        min = pb;
        out = b;
    }
    if pc < min {
        out = c;
    }

    out
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(super) fn filter_paeth_stbi(a: i16, b: i16, c: i16) -> u8 {
    // Decoding optimizes better with this algorithm than with `filter_paeth`
    //
    // This formulation looks very different from the reference in the PNG spec, but is
    // actually equivalent and has favorable data dependencies and admits straightforward
    // generation of branch-free code, which helps performance significantly.
    //
    // Adapted from public domain PNG implementation:
    // https://github.com/nothings/stb/blob/5c205738c191bcb0abc65c4febfa9bd25ff35234/stb_image.h#L4657-L4668
    let thresh = c * 3 - (a + b);
    let lo = a.min(b);
    let hi = a.max(b);
    let t0 = if hi <= thresh { lo } else { c };
    let t1 = if thresh <= lo { hi } else { t0 };
    t1 as u8
}

#[allow(unreachable_code)]
#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn row<const N: usize>(previous: &[u8], current: &mut [u8]) {
    let (chunks, _) = current.as_chunks_mut::<N>();
    let (above_chunks, _) = previous.as_chunks::<N>();
    let mut left = [0u8; N];
    let mut top_left = [0u8; N];
    for (chunk, above) in chunks.iter_mut().zip(above_chunks) {
        for ((curr, &up), (a, c)) in chunk
            .iter_mut()
            .zip(above)
            .zip(left.iter_mut().zip(top_left.iter_mut()))
        {
            let out = (*curr).wrapping_add(filter_paeth(*a, up, *c));
            *curr = out;
            *a = out;
            *c = up;
        }
    }
}

#[allow(unreachable_code)]
#[cfg(not(target_arch = "x86_64"))]
pub(super) fn unfilter(tbpp: BytesPerPixel, previous: &[u8], current: &mut [u8]) {
    match tbpp {
        BytesPerPixel::One => row::<1>(previous, current),
        BytesPerPixel::Two => row::<2>(previous, current),
        BytesPerPixel::Three => row::<3>(previous, current),
        BytesPerPixel::Four => row::<4>(previous, current),
        BytesPerPixel::Six => row::<6>(previous, current),
        BytesPerPixel::Eight => row::<8>(previous, current),
    }
}

/// The `x86_64` path keeps intermediate values as `i16` so the stb Paeth
/// formulation does not cast between `u8` and `i16` vectors each pixel.
#[allow(unreachable_code)]
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn row<const N: usize>(previous: &[u8], current: &mut [u8]) {
    let (chunks, _) = current.as_chunks_mut::<N>();
    let (above_chunks, _) = previous.as_chunks::<N>();
    let mut left = [0i16; N];
    let mut top_left = [0i16; N];
    for (chunk, above) in chunks.iter_mut().zip(above_chunks) {
        for ((curr, &up), (a, c)) in chunk
            .iter_mut()
            .zip(above)
            .zip(left.iter_mut().zip(top_left.iter_mut()))
        {
            let up = i16::from(up);
            let out = (*curr).wrapping_add(filter_paeth_stbi(*a, up, *c));
            *curr = out;
            *a = i16::from(out);
            *c = up;
        }
    }
}

#[allow(unreachable_code)]
#[cfg(target_arch = "x86_64")]
pub(super) fn unfilter(tbpp: BytesPerPixel, previous: &[u8], current: &mut [u8]) {
    match tbpp {
        BytesPerPixel::One => row::<1>(previous, current),
        BytesPerPixel::Two => row::<2>(previous, current),
        BytesPerPixel::Three => row::<3>(previous, current),
        BytesPerPixel::Four => row::<4>(previous, current),
        BytesPerPixel::Six => row::<6>(previous, current),
        BytesPerPixel::Eight => row::<8>(previous, current),
    }
}
