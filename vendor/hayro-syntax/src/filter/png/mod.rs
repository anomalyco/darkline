//! Taken from the png crate, see <https://github.com/image-rs/image-png/blob/master/src/filter/mod.rs>

mod paeth;

#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub(crate) enum BytesPerPixel {
    One = 1,
    Two = 2,
    Three = 3,
    Four = 4,
    Six = 6,
    Eight = 8,
}

// Note: This impl is not from the png crate.
impl BytesPerPixel {
    pub(crate) fn from_row_len(row_len: usize, bpp: usize) -> Option<Self> {
        if !row_len.is_multiple_of(bpp) {
            return None;
        }

        match bpp {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            3 => Some(Self::Three),
            4 => Some(Self::Four),
            6 => Some(Self::Six),
            8 => Some(Self::Eight),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RowFilter {
    NoFilter = 0,
    Sub = 1,
    Up = 2,
    Avg = 3,
    Paeth = 4,
}

impl RowFilter {
    pub(crate) fn from_u8(n: u8) -> Option<Self> {
        match n {
            0 => Some(Self::NoFilter),
            1 => Some(Self::Sub),
            2 => Some(Self::Up),
            3 => Some(Self::Avg),
            4 => Some(Self::Paeth),
            _ => None,
        }
    }
}

#[inline(always)]
fn sub<const N: usize>(current: &mut [u8]) {
    let (chunks, _) = current.as_chunks_mut::<N>();
    let mut prev = [0u8; N];
    for chunk in chunks {
        for (curr, left) in chunk.iter_mut().zip(prev.iter_mut()) {
            *left = (*left).wrapping_add(*curr);
            *curr = *left;
        }
    }
}

#[inline(always)]
fn avg_no_prev<const N: usize>(current: &mut [u8]) {
    let (chunks, _) = current.as_chunks_mut::<N>();
    let mut prev = [0u8; N];
    for chunk in chunks {
        for (curr, left) in chunk.iter_mut().zip(prev.iter_mut()) {
            let value = (*curr).wrapping_add(*left / 2);
            *left = value;
            *curr = value;
        }
    }
}

#[inline(always)]
fn avg<const N: usize>(previous: &[u8], current: &mut [u8]) {
    let (chunks, _) = current.as_chunks_mut::<N>();
    let (above_chunks, _) = previous.as_chunks::<N>();
    let mut prev = [0u8; N];
    for (chunk, above) in chunks.iter_mut().zip(above_chunks) {
        for ((curr, &up), left) in chunk.iter_mut().zip(above).zip(prev.iter_mut()) {
            *left = (*curr).wrapping_add(((u16::from(up) + u16::from(*left)) / 2) as u8);
            *curr = *left;
        }
    }
}

pub(crate) fn unfilter(
    mut filter: RowFilter,
    tbpp: BytesPerPixel,
    previous: &[u8],
    current: &mut [u8],
) {
    use self::RowFilter::*;

    // If the previous row is empty, then treat it as if it were filled with zeros.
    if previous.is_empty() {
        if filter == Paeth {
            filter = Sub;
        } else if filter == Up {
            filter = NoFilter;
        }
    }

    match filter {
        NoFilter => {}
        Sub => match tbpp {
            BytesPerPixel::One => sub::<1>(current),
            BytesPerPixel::Two => sub::<2>(current),
            BytesPerPixel::Three => sub::<3>(current),
            BytesPerPixel::Four => sub::<4>(current),
            BytesPerPixel::Six => sub::<6>(current),
            BytesPerPixel::Eight => sub::<8>(current),
        },
        Up => {
            for (curr, &above) in current.iter_mut().zip(previous) {
                *curr = curr.wrapping_add(above);
            }
        }
        Avg if previous.is_empty() => match tbpp {
            BytesPerPixel::One => avg_no_prev::<1>(current),
            BytesPerPixel::Two => avg_no_prev::<2>(current),
            BytesPerPixel::Three => avg_no_prev::<3>(current),
            BytesPerPixel::Four => avg_no_prev::<4>(current),
            BytesPerPixel::Six => avg_no_prev::<6>(current),
            BytesPerPixel::Eight => avg_no_prev::<8>(current),
        },
        Avg => match tbpp {
            BytesPerPixel::One => avg::<1>(previous, current),
            BytesPerPixel::Two => avg::<2>(previous, current),
            BytesPerPixel::Three => avg::<3>(previous, current),
            BytesPerPixel::Four => avg::<4>(previous, current),
            BytesPerPixel::Six => avg::<6>(previous, current),
            BytesPerPixel::Eight => avg::<8>(previous, current),
        },
        Paeth => paeth::unfilter(tbpp, previous, current),
    }
}
