/*!
PDF content operators.

This module provides facilities to read and interpret PDF content streams using
high-level types.

```
use hayro_syntax::object::Number;
use hayro_syntax::content::*;
use hayro_syntax::content::ops::*;

let content_stream = b"1 0 0 -1 0 200 cm
0 1.0 0 rg
0 0 m
200 0 l
200 200 l
0 200 l
h
f";

let mut iter = TypedIter::new(content_stream);
assert!(matches!(iter.next(), Some(TypedInstruction::Transform(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::NonStrokeColorDeviceRgb(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::MoveTo(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::LineTo(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::LineTo(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::LineTo(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::ClosePath(_))));
assert!(matches!(iter.next(), Some(TypedInstruction::FillPathNonZero(_))));
```
*/

#[cfg(feature = "std")]
mod blank;
#[allow(missing_docs)]
pub mod ops;
#[cfg(feature = "unsafe")]
pub mod stream;

#[cfg(feature = "std")]
pub use blank::{BlankText, Installed};

use crate::content::ops::TypedInstruction;
use crate::object;
use crate::object::dict::InlineImageDict;
use crate::object::name::{Name, skip_name_like};
use crate::object::{Array, Number, Object, Stream};
use crate::reader::Reader;
use crate::reader::{Readable, ReaderContext, ReaderExt, Skippable};
use crate::trivia::{is_regular_character, is_white_space_character};
use crate::util::find_needle;
use alloc::vec::Vec;
use core::fmt::{Debug, Display, Formatter};
use core::ops::Deref;
use smallvec::SmallVec;

// `scn` with 32 DeviceN components and a pattern name.
const OPERANDS_THRESHOLD: usize = 33;
const INLINE_COLOR_COMPONENTS: usize = 4;

impl Debug for Operator<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0.as_str())
    }
}

impl Display for Operator<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0.as_str())
    }
}

/// A content stream operator.
#[derive(Clone, PartialEq)]
pub struct Operator<'a>(Name<'a>);

impl Deref for Operator<'_> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl Skippable for Operator<'_> {
    fn skip(r: &mut Reader<'_>, _: bool) -> Option<()> {
        skip_name_like(r, false).map(|_| ())
    }
}

impl<'a> Readable<'a> for Operator<'a> {
    fn read(r: &mut Reader<'a>, _: &ReaderContext<'a>) -> Option<Self> {
        let start = r.offset();
        let mut escaped = false;
        while let Some(b) = r.peek_byte().filter(|b| is_regular_character(*b)) {
            escaped |= b == b'#';
            r.forward();
        }

        let data = r.range(start..r.offset())?;
        if data.is_empty() {
            return None;
        }

        let name = if escaped {
            Name::new_escaped(data)?
        } else {
            Name::new_unescaped(data)
        };

        Some(Self(name))
    }
}

/// An iterator over operators in the PDF content streams, providing raw access to the instructions.
#[derive(Debug, Clone)]
pub struct UntypedIter<'a> {
    reader: Reader<'a>,
    stack: Stack<'a>,
    operator: Option<Operator<'a>>,
}

impl<'a> UntypedIter<'a> {
    /// Create a new untyped iterator.
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            reader: Reader::new(data),
            stack: Stack::new(),
            operator: None,
        }
    }

    /// Create a new empty untyped iterator.
    pub fn empty() -> Self {
        Self {
            reader: Reader::new(&[]),
            stack: Stack::new(),
            operator: None,
        }
    }

    /// Return the next instruction.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Instruction<'_, 'a>> {
        self.stack.clear();

        let operator = read_instruction(&mut self.reader, &mut self.stack)?;
        self.operator = Some(operator);
        Some(Instruction {
            operands: &self.stack,
            operator: self.operator.as_ref().unwrap(),
        })
    }
}

fn read_instruction<'a>(r: &mut Reader<'a>, stack: &mut Stack<'a>) -> Option<Operator<'a>> {
    // Keeps the read position in a register; must be written back before calling out.
    let mut cur = r.clone();

    loop {
        cur.skip_white_spaces_and_comments();

        let Some(first) = cur.peek_byte() else {
            *r = cur;
            return None;
        };

        if matches!(first, b'.' | b'+' | b'-' | b'0'..=b'9') {
            let start = cur.offset();
            match Number::read_simple(&mut cur) {
                Some(number) => {
                    if stack.push(Object::Number(number)).is_none() {
                        *r = cur;
                        return None;
                    }
                    continue;
                }
                None => cur.jump(start),
            }
        }

        match first {
            // I believe booleans/null never appear as an operator?
            b'.' | b'+' | b'-' | b'0'..=b'9' | b'/' | b'[' | b'<' | b'(' => {
                *r = cur;
                read_operand(r, stack)?;
                cur = r.clone();
            }
            _ => {
                *r = cur;
                let Some(operator) = r.read_without_context::<Operator<'a>>() else {
                    r.jump_to_end();
                    return None;
                };

                // Inline images need special casing...
                if operator.as_ref() == b"BI" {
                    read_inline_image(r, stack)?;
                }

                return Some(operator);
            }
        }
    }
}

fn read_operand<'a>(r: &mut Reader<'a>, stack: &mut Stack<'a>) -> Option<()> {
    // See issue 994. In all sane scenarios, if the next byte is a number
    // it has to be an operand (a number). However, it's possible that
    // the number is followed by a regular character, in which case it
    // should behave more like an operator (even though there exists
    // no operator that starts with a number). In order to preserve
    // similar behavior to Acrobat and Chromium, we try to consume
    // such an operator and then simply skip it.
    if let Some(object) = r.read_without_context::<Object<'a>>() {
        stack.push(object)
    } else if r.read_without_context::<Operator<'a>>().is_some() {
        stack.clear();
        Some(())
    } else {
        None
    }
}

fn read_inline_image<'a>(r: &mut Reader<'a>, stack: &mut Stack<'a>) -> Option<()> {
    // The ID operator will already be consumed by this.
    let inline_dict = r.read_without_context::<InlineImageDict<'_>>()?;
    let dict = inline_dict.get_dict().clone();

    // One whitespace after "ID".
    r.read_white_space()?;

    let stream_data = r.tail()?;
    let start_offset = r.offset();

    'outer: while let Some(pos) = find_needle(r.tail()?, b"EI") {
        r.read_bytes(pos)?;

        if r.peek_bytes(2) == Some(b"EI") {
            // If the following character is not a whitespace character, then we are in a ASCII-85 stream.
            if r.peek_bytes(3)
                .is_some_and(|b| !is_white_space_character(b[2]))
            {
                r.read_bytes(3)?;

                continue;
            }

            let end_offset = r.offset() - start_offset;
            let image_data = &stream_data[..end_offset];

            let stream = Stream::new(image_data, dict.clone());

            // Note that there is a possibility that the encoded stream data
            // contains the "EI" operator as part of the data, in which case we
            // cannot confidently know whether we have hit the actual end of the
            // stream. See also <https://github.com/pdf-association/pdf-issues/issues/543>
            // PDF 2.0 does have a `/Length` attribute we can read, but since it's relatively
            // new we don't bother trying to read it.
            let tail = &r.tail()?[2..];
            let mut find_reader = Reader::new(tail);
            let mut binary = BinaryTracker::default();
            let mut is_content = None;
            let mut next_bi = find_needle(tail, b"BI");

            while !find_reader.at_end() {
                let offset = find_reader.offset();

                if next_bi.is_some_and(|bi| bi < offset) {
                    next_bi = find_needle(&tail[offset..], b"BI").map(|bi| offset + bi);
                }

                let next_ei = find_needle(&tail[offset..], b"EI").map(|ei| offset + ei);

                let (next_pos, is_ei) = match (next_ei, next_bi) {
                    (Some(ei), Some(bi)) if ei <= bi => (ei, true),
                    (Some(_), Some(bi)) => (bi, false),
                    (Some(ei), None) => (ei, true),
                    (None, Some(bi)) => (bi, false),
                    (None, None) => break,
                };

                find_reader.read_bytes(next_pos - offset)?;

                if is_ei {
                    // If there is any binary data in-between, we for sure
                    // have not reached the end.
                    if binary.found_before(tail, next_pos) {
                        r.read_bytes(2)?;
                        continue 'outer;
                    }

                    // Otherwise, the only possibility that we reached an
                    // "EI", even though the previous one was valid, is
                    // that it's part of a string in the content
                    // stream that follows the inline image. Therefore,
                    // it should be valid to interpret `tail` as a content
                    // stream.
                    if !*is_content.get_or_insert_with(|| starts_with_content(tail)) {
                        // Seems like the data in-between is not a valid content
                        // stream, so we are likely still within the image data.
                        r.read_bytes(2)?;
                        continue 'outer;
                    }
                } else {
                    // Possibly another inline image, if so, the previously found "EI"
                    // is indeed the end of data.
                    let mut cloned = find_reader.clone();
                    cloned.read_bytes(2)?;
                    if cloned
                        .read_without_context::<InlineImageDict<'_>>()
                        .is_some()
                    {
                        break;
                    }
                }

                find_reader.read_byte()?;
            }

            stack.push(Object::Stream(stream))?;

            r.read_bytes(2)?;
            r.skip_white_spaces();

            break;
        }
    }

    Some(())
}

fn starts_with_content(data: &[u8]) -> bool {
    let mut iter = TypedIter::new(data);
    let mut counter = 0;

    while let Some(op) = iter.next() {
        // If we have read more than 20 valid operators, it should be
        // safe to assume that we are in a content stream, so abort
        // early. The only situation where this could reasonably
        // be violated is if we have 20 subsequent instances of
        // q/Q in the image data, which seems very unlikely.
        if counter >= 20 {
            return true;
        }

        if matches!(
            op,
            TypedInstruction::NextLineAndShowText(_)
                | TypedInstruction::ShowText(_)
                | TypedInstruction::ShowTexts(_)
                | TypedInstruction::ShowTextWithParameters(_)
        ) {
            return true;
        }

        counter += 1;
    }

    false
}

// Content streams only hold non-ASCII bytes within strings, so one outside
// of them means that we are still within binary image data.
#[derive(Default)]
struct BinaryTracker {
    pos: usize,
    string_depth: usize,
    escaped: bool,
    found: bool,
}

impl BinaryTracker {
    fn found_before(&mut self, data: &[u8], end: usize) -> bool {
        if self.found || end <= self.pos {
            return self.found;
        }

        for (i, &b) in data[self.pos..end].iter().enumerate() {
            if self.string_depth > 0 {
                if self.escaped {
                    self.escaped = false;
                } else if b == b'\\' {
                    self.escaped = true;
                } else if b == b'(' {
                    self.string_depth += 1;
                } else if b == b')' {
                    self.string_depth -= 1;
                }
            } else if !b.is_ascii() {
                self.found = true;
                self.pos += i;
                return true;
            } else if b == b'(' {
                self.string_depth = 1;
            }
        }

        self.pos = end;
        false
    }
}

// A numeric path instruction need not pass through a stack of general
// objects. Speculate on a copy: unusual numbers, comments, escaped names
// and recovery from malformed operand counts all use the original parser.
fn numeric<'a, 'b>(reader: &mut Reader<'a>) -> Option<TypedInstruction<'b, 'a>> {
    let mut r = reader.clone();
    r.skip_white_spaces();
    let mut args = [Number::ZERO; 6];
    let mut n = 0;
    while matches!(r.peek_byte()?, b'0'..=b'9' | b'.' | b'-' | b'+') {
        *args.get_mut(n)? = Number::read_simple(&mut r)?;
        n += 1;
        r.skip_white_spaces();
    }
    let op = r.read_byte()?;
    let [x, y, a, b, c, d] = args;
    if r.peek_byte().is_some_and(is_regular_character) {
        let instruction = match (n, op, r.read_byte()?) {
            (4, b'r', b'e') => ops::RectPath(x, y, a, b).into(),
            (2, b'T', b'd') => ops::NextLine(x, y).into(),
            (6, b'T', b'm') => ops::SetTextMatrix(x, y, a, b, c, d).into(),
            (0, b'B', b'T') => ops::BeginText.into(),
            (0, b'E', b'T') => ops::EndText.into(),
            (3, b'r', b'g') => ops::NonStrokeColorDeviceRgb(x, y, a).into(),
            _ => return None,
        };
        if is_regular_character(r.peek_byte()?) {
            return None;
        }
        reader.jump(r.offset());
        return Some(instruction);
    }
    if !is_white_space_character(r.peek_byte()?) {
        return None;
    }
    let instruction = match (n, op) {
        (2, b'm') => ops::MoveTo(x, y).into(),
        (2, b'l') => ops::LineTo(x, y).into(),
        (4, b'v') => ops::CubicStartTo(x, y, a, b).into(),
        (4, b'y') => ops::CubicEndTo(x, y, a, b).into(),
        (6, b'c') => ops::CubicTo(x, y, a, b, c, d).into(),
        (0, b'h') => ops::ClosePath.into(),
        (0, b'f') => ops::FillPathNonZero.into(),
        (0, b'S') => ops::StrokePath.into(),
        _ => return None,
    };
    reader.jump(r.offset());
    Some(instruction)
}

/// PDF whitespace bytes as a direct lookup table.
const PDF_SPACE: [u8; 256] = {
    let mut table = [0u8; 256];
    table[0x00] = 1;
    table[0x09] = 1;
    table[0x0a] = 1;
    table[0x0c] = 1;
    table[0x0d] = 1;
    table[0x20] = 1;
    table
};

#[inline(always)]
fn skip_pdf_space(data: &[u8], pos: &mut usize) {
    let mut p = *pos;
    let len = data.len();
    while p < len {
        let b = data[p];
        if b > b' ' || PDF_SPACE[usize::from(b)] == 0 {
            break;
        }
        p += 1;
    }
    *pos = p;
}

#[inline(always)]
fn text_token(data: &[u8], pos: &mut usize, op: &[u8]) -> Option<()> {
    skip_pdf_space(data, pos);
    if !data.get(*pos..)?.starts_with(op) {
        return None;
    }
    *pos += op.len();
    (!is_regular_character(*data.get(*pos)?)).then_some(())
}

#[inline]
fn simple_number_span(data: &[u8], pos: &mut usize) -> Option<(usize, usize)> {
    skip_pdf_space(data, pos);
    let start = *pos;
    let mut p = start;
    if matches!(data.get(p), Some(b'+' | b'-')) {
        p += 1;
    }
    let mut digits = 0usize;
    while let Some(&b) = data.get(p) {
        if b.wrapping_sub(b'0') < 10 {
            digits += 1;
            p += 1;
        } else {
            break;
        }
    }
    if data.get(p) == Some(&b'.') {
        p += 1;
        while let Some(&b) = data.get(p) {
            if b.wrapping_sub(b'0') < 10 {
                digits += 1;
                p += 1;
            } else {
                break;
            }
        }
    }
    if digits == 0
        || digits > 18
        || data.get(p).is_some_and(|&b| is_regular_character(b))
    {
        return None;
    }
    *pos = p;
    Some((start, p))
}

#[inline]
fn parse_number_slice(slice: &[u8]) -> Option<Number> {
    let mut r = Reader::new(slice);
    let number = Number::read_simple(&mut r)?;
    (r.offset() == slice.len()).then_some(number)
}

/// Parse one positioned text object from `data` using the same syntax as
/// [`TypedIter::positioned_text`] for simple unescaped literal strings.
///
/// Returns the consumed byte count, font size, text matrix and literal string
/// bytes. The input must end the object with a non-regular byte after `ET`.
pub fn parse_positioned_text_slice<'a>(
    data: &'a [u8],
    font: &[u8],
) -> Option<(usize, f32, [f64; 6], &'a [u8])> {
    if font.contains(&b'#') || !font.iter().all(|&b| is_regular_character(b)) {
        return None;
    }
    let mut p = 0usize;
    text_token(data, &mut p, b"BT")?;
    skip_pdf_space(data, &mut p);
    if data.get(p) != Some(&b'/') {
        return None;
    }
    p += 1;
    if !data.get(p..)?.starts_with(font) {
        return None;
    }
    p += font.len();
    if is_regular_character(*data.get(p)?) {
        return None;
    }
    let (size_start, size_end) = simple_number_span(data, &mut p)?;
    let size = parse_number_slice(data.get(size_start..size_end)?)?.as_f32();
    text_token(data, &mut p, b"Tf")?;
    let (a_start, a_end) = simple_number_span(data, &mut p)?;
    let (b_start, b_end) = simple_number_span(data, &mut p)?;
    skip_pdf_space(data, &mut p);
    let matrix = if data.get(p) == Some(&b'T') {
        text_token(data, &mut p, b"Td")?;
        [
            1.,
            0.,
            0.,
            1.,
            parse_number_slice(data.get(a_start..a_end)?)?.as_f64(),
            parse_number_slice(data.get(b_start..b_end)?)?.as_f64(),
        ]
    } else {
        let (c_start, c_end) = simple_number_span(data, &mut p)?;
        let (d_start, d_end) = simple_number_span(data, &mut p)?;
        let (e_start, e_end) = simple_number_span(data, &mut p)?;
        let (f_start, f_end) = simple_number_span(data, &mut p)?;
        text_token(data, &mut p, b"Tm")?;
        [
            parse_number_slice(data.get(a_start..a_end)?)?.as_f64(),
            parse_number_slice(data.get(b_start..b_end)?)?.as_f64(),
            parse_number_slice(data.get(c_start..c_end)?)?.as_f64(),
            parse_number_slice(data.get(d_start..d_end)?)?.as_f64(),
            parse_number_slice(data.get(e_start..e_end)?)?.as_f64(),
            parse_number_slice(data.get(f_start..f_end)?)?.as_f64(),
        ]
    };
    skip_pdf_space(data, &mut p);
    let array = data.get(p) == Some(&b'[');
    if array {
        p += 1;
        skip_pdf_space(data, &mut p);
    }
    if data.get(p) != Some(&b'(') {
        return None;
    }
    p += 1;
    let literal_start = p;
    let literal_end = loop {
        match data.get(p) {
            Some(b')') => break p,
            Some(b'\\' | b'(' | b'\r' | b'\n') => return None,
            Some(_) => p += 1,
            None => return None,
        }
    };
    p = literal_end + 1;
    if array {
        skip_pdf_space(data, &mut p);
        if data.get(p) != Some(&b']') {
            return None;
        }
        p += 1;
        text_token(data, &mut p, b"TJ")?;
    } else {
        text_token(data, &mut p, b"Tj")?;
    }
    text_token(data, &mut p, b"ET")?;
    Some((p, size, matrix, &data[literal_start..literal_end]))
}

struct BlankTextBlock<'a> {
    next: usize,
    size_bits: u32,
    linear_bits: [u64; 4],
    tx: (usize, usize),
    ty: (usize, usize),
    _marker: core::marker::PhantomData<&'a [u8]>,
}

#[allow(clippy::too_many_arguments)]
fn parse_blank_text_block<'a>(
    data: &'a [u8],
    start: usize,
    font: &[u8],
    runs: &[(u32, [u64; 4], [u64; 4])],
    cur_idx: &mut usize,
    cached_size_slice: &mut Option<&'a [u8]>,
    cached_abcd_slice: &mut Option<&'a [u8]>,
) -> Option<BlankTextBlock<'a>> {
    // `[1.0, 0.0, 0.0, 1.0]` as f64 bit patterns.
    const IDENTITY: [u64; 4] = [0x3ff0_0000_0000_0000, 0, 0, 0x3ff0_0000_0000_0000];

    let mut p = start;
    text_token(data, &mut p, b"BT")?;
    skip_pdf_space(data, &mut p);
    if data.get(p) != Some(&b'/') {
        return None;
    }
    p += 1;
    if !data.get(p..)?.starts_with(font) {
        return None;
    }
    p += font.len();
    if is_regular_character(*data.get(p)?) {
        return None;
    }
    let (size_start, size_end) = simple_number_span(data, &mut p)?;
    let size_slice = data.get(size_start..size_end)?;
    text_token(data, &mut p, b"Tf")?;
    let (n1s, n1e) = simple_number_span(data, &mut p)?;
    let (n2s, n2e) = simple_number_span(data, &mut p)?;
    skip_pdf_space(data, &mut p);
    let abcd_slice;
    let tx;
    let ty;
    let is_td;
    let tm_spans;
    if data.get(p) == Some(&b'T') {
        text_token(data, &mut p, b"Td")?;
        abcd_slice = None;
        tx = (n1s, n1e);
        ty = (n2s, n2e);
        is_td = true;
        tm_spans = None;
    } else {
        let (n3s, n3e) = simple_number_span(data, &mut p)?;
        let (n4s, n4e) = simple_number_span(data, &mut p)?;
        let (n5s, n5e) = simple_number_span(data, &mut p)?;
        let (n6s, n6e) = simple_number_span(data, &mut p)?;
        text_token(data, &mut p, b"Tm")?;
        abcd_slice = Some(data.get(n1s..n4e)?);
        tx = (n5s, n5e);
        ty = (n6s, n6e);
        is_td = false;
        tm_spans = Some((n3s, n3e, n4s, n4e));
    }
    let (size_bits, linear_bits) =
        if *cached_size_slice == Some(size_slice) && *cached_abcd_slice == abcd_slice {
            let run = runs.get(*cur_idx)?;
            (run.0, run.1)
        } else {
            let size_bits = parse_number_slice(size_slice)?.as_f32().to_bits();
            let linear_bits = if is_td {
                IDENTITY
            } else {
                let (n3s, n3e, n4s, n4e) = tm_spans?;
                let a = parse_number_slice(data.get(n1s..n1e)?)?.as_f64();
                let b = parse_number_slice(data.get(n2s..n2e)?)?.as_f64();
                let c = parse_number_slice(data.get(n3s..n3e)?)?.as_f64();
                let d = parse_number_slice(data.get(n4s..n4e)?)?.as_f64();
                [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()]
            };
            let Some(idx) = runs
                .iter()
                .position(|(s, l, _)| *s == size_bits && *l == linear_bits)
            else {
                return None;
            };
            *cur_idx = idx;
            *cached_size_slice = Some(size_slice);
            *cached_abcd_slice = abcd_slice;
            (size_bits, linear_bits)
        };
    skip_pdf_space(data, &mut p);
    let array = data.get(p) == Some(&b'[');
    if array {
        p += 1;
        skip_pdf_space(data, &mut p);
    }
    if data.get(p) != Some(&b'(') {
        return None;
    }
    p += 1;
    let text_start = p;
    loop {
        let b = *data.get(p)?;
        if b == b')' {
            break;
        }
        if matches!(b, b'\\' | b'(' | b'\r' | b'\n') {
            return None;
        }
        p += 1;
    }
    let marks = runs[*cur_idx].2;
    for &c in data.get(text_start..p)? {
        if marks[usize::from(c >> 6)] & (1u64 << (c & 63)) == 0 {
            return None;
        }
    }
    p += 1;
    if array {
        skip_pdf_space(data, &mut p);
        if data.get(p) != Some(&b']') {
            return None;
        }
        p += 1;
        text_token(data, &mut p, b"TJ")?;
    } else {
        text_token(data, &mut p, b"Tj")?;
    }
    text_token(data, &mut p, b"ET")?;
    Some(BlankTextBlock {
        next: p,
        size_bits,
        linear_bits,
        tx,
        ty,
        _marker: core::marker::PhantomData,
    })
}

/// Skip complete positioned text objects whose characters are all marked in
/// one of `runs`. Returns the consumed byte count, the last committed
/// object's font size and its text matrix, or `None` if no complete object
/// matched.
pub fn skip_blank_positioned_texts_slice(
    data: &[u8],
    font: &[u8],
    runs: &[(u32, [u64; 4], [u64; 4])],
) -> Option<(usize, f32, [f64; 6])> {
    if font.contains(&b'#') || !font.iter().all(|&b| is_regular_character(b)) {
        return None;
    }
    let mut cur_idx = 0usize;
    let mut cached_size_slice: Option<&[u8]> = None;
    let mut cached_abcd_slice: Option<&[u8]> = None;
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut last_tx_slice = (0usize, 0usize);
    let mut last_ty_slice = (0usize, 0usize);
    let mut last_size_bits = 0u32;
    let mut last_linear_bits = [0u64; 4];
    let mut last_committed = 0usize;
    loop {
        let Some(block) = parse_blank_text_block(
            data,
            pos,
            font,
            runs,
            &mut cur_idx,
            &mut cached_size_slice,
            &mut cached_abcd_slice,
        ) else {
            break;
        };
        pos = block.next;
        last_committed = pos;
        last_tx_slice = block.tx;
        last_ty_slice = block.ty;
        last_size_bits = block.size_bits;
        last_linear_bits = block.linear_bits;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let tx = parse_number_slice(data.get(last_tx_slice.0..last_tx_slice.1)?)?.as_f64();
    let ty = parse_number_slice(data.get(last_ty_slice.0..last_ty_slice.1)?)?.as_f64();
    let matrix = [
        f64::from_bits(last_linear_bits[0]),
        f64::from_bits(last_linear_bits[1]),
        f64::from_bits(last_linear_bits[2]),
        f64::from_bits(last_linear_bits[3]),
        tx,
        ty,
    ];
    Some((last_committed, f32::from_bits(last_size_bits), matrix))
}

/// An iterator over PDF content streams that provide access to the instructions
/// in a typed fashion.
#[derive(Clone)]
pub struct TypedIter<'a> {
    untyped: UntypedIter<'a>,
    #[cfg(feature = "std")]
    blank: Option<alloc::rc::Rc<BlankText>>,
}

/// Last segmented stroke's start and end points returned by `TypedIter::stroke_segments`.
pub type StrokeSegment = ((f64, f64), (f64, f64));

impl<'a> TypedIter<'a> {
    /// Create a new typed iterator.
    pub fn new(data: &'a [u8]) -> Self {
        Self::from_untyped(UntypedIter::new(data))
    }

    pub(crate) fn from_untyped(untyped: UntypedIter<'a>) -> Self {
        Self {
            untyped,
            #[cfg(feature = "std")]
            blank: BlankText::installed(),
        }
    }

    /// Return the next typed instruction.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<TypedInstruction<'_, 'a>> {
        self.next_complete(true)
    }

    /// Position of the next instruction, including its leading whitespace.
    #[inline]
    pub fn offset(&self) -> usize {
        self.untyped.reader.offset()
    }

    /// A positioned text object reusing the selected simple font. Fuse the
    /// common sequence into a single read, leaving split instructions,
    /// adjustments, multiple strings and font changes for normal dispatch.
    pub fn positioned_text(&mut self, font: &[u8]) -> Option<(f32, [f64; 6], object::String<'a>)> {
        fn token(r: &mut Reader<'_>, op: &[u8]) -> Option<()> {
            r.skip_white_spaces();
            r.forward_tag(op)?;
            (!is_regular_character(r.peek_byte()?)).then_some(())
        }
        fn number(r: &mut Reader<'_>) -> Option<Number> {
            r.skip_white_spaces();
            Number::read_simple(r)
        }

        let mut r = self.untyped.reader.clone();
        token(&mut r, b"BT")?;
        r.skip_white_spaces();
        if font.contains(&b'#')
            || !font.iter().all(|&b| is_regular_character(b))
            || r.forward_tag(b"/").is_none()
            || r.forward_tag(font).is_none()
            || is_regular_character(r.peek_byte()?)
        {
            return None;
        }
        let size = number(&mut r)?.as_f32();
        token(&mut r, b"Tf")?;
        let a = number(&mut r)?.as_f64();
        let b = number(&mut r)?.as_f64();
        r.skip_white_spaces();
        let matrix = if r.peek_byte() == Some(b'T') {
            token(&mut r, b"Td")?;
            [1., 0., 0., 1., a, b]
        } else {
            let mut m = [a, b, 0., 0., 0., 0.];
            for v in &mut m[2..] {
                *v = number(&mut r)?.as_f64();
            }
            token(&mut r, b"Tm")?;
            m
        };
        r.skip_white_spaces();
        let array = r.forward_tag(b"[").is_some();
        r.skip_white_spaces();
        let text = if r.peek_byte() == Some(b'(') {
            let start = r.offset() + 1;
            let data = r.data;
            let mut end = start;
            while let Some(&b) = data.get(end) {
                if b == b')' || matches!(b, b'\\' | b'(' | b'\r' | b'\n') {
                    break;
                }
                end += 1;
            }
            if data.get(end) == Some(&b')') {
                r.jump(end + 1);
                object::String::from_borrowed(&data[start..end])
            } else {
                r.read_without_context::<object::String<'_>>()?
            }
        } else {
            r.read_without_context::<object::String<'_>>()?
        };
        if array {
            r.skip_white_spaces();
            r.forward_tag(b"]")?;
            token(&mut r, b"TJ")?;
        } else {
            token(&mut r, b"Tj")?;
        }
        token(&mut r, b"ET")?;
        #[cfg(feature = "std")]
        let text = match &self.blank {
            Some(blank) if blank.run(font, size, &matrix, text.as_bytes()) => {
                object::String::from_borrowed(b"")
            }
            _ => text,
        };
        self.untyped.reader.jump(r.offset());
        Some((size, matrix, text))
    }

    /// Skip a run of fused positioned text objects whose characters are all
    /// marked as leaving no ink, returning the final object's size and matrix.
    #[cfg(not(feature = "std"))]
    pub fn skip_blank_positioned_texts(&mut self, _font: &[u8]) -> Option<(f32, [f64; 6])> {
        None
    }

    /// Skip a run of fused positioned text objects whose characters are all
    /// marked as leaving no ink, returning the final object's size and matrix.
    #[cfg(feature = "std")]
    pub fn skip_blank_positioned_texts(&mut self, font: &[u8]) -> Option<(f32, [f64; 6])> {
        let runs = self.blank_all_marks(font)?;
        let offset = self.untyped.reader.offset();
        let tail = self.untyped.reader.data.get(offset..)?;
        let (consumed, size, matrix) =
            skip_blank_positioned_texts_slice(tail, font, &runs)?;
        if let Some(blank) = &self.blank {
            let _ = blank.run(font, size, &matrix, b"");
        }
        self.untyped.reader.jump(offset.checked_add(consumed)?);
        Some((size, matrix))
    }

    /// All installed blank-text marks runs for `font`, fast-cached entry first.
    #[cfg(not(feature = "std"))]
    pub fn blank_all_marks(
        &self,
        _font: &[u8],
    ) -> Option<alloc::vec::Vec<(u32, [u64; 4], [u64; 4])>> {
        None
    }

    /// All installed blank-text marks runs for `font`, fast-cached entry first.
    #[cfg(feature = "std")]
    pub fn blank_all_marks(
        &self,
        font: &[u8],
    ) -> Option<alloc::vec::Vec<(u32, [u64; 4], [u64; 4])>> {
        self.blank.as_ref()?.all_marks(font)
    }

    /// The installed blank-text marks for `font`, if present and fast-cached.
    #[cfg(not(feature = "std"))]
    pub fn blank_fast_marks(&self, _font: &[u8]) -> Option<(u32, [u64; 4], [u64; 4])> {
        None
    }

    /// The installed blank-text marks for `font`, if present and fast-cached.
    #[cfg(feature = "std")]
    pub fn blank_fast_marks(&self, font: &[u8]) -> Option<(u32, [u64; 4], [u64; 4])> {
        self.blank.as_ref()?.fast_marks(font)
    }

    /// Split a possible run at tentative stroke boundaries. These are
    /// speculative: an S might be inside a string or a different operator.
    /// Only a contiguous prefix accepted by `points` can be committed.
    pub fn point_parts(&self, workers: usize) -> Vec<&'a [u8]> {
        let r = &self.untyped.reader;
        let mut rest = &r.data[r.offset..];
        let mut parts = Vec::new();
        let stride = rest.len().div_ceil(workers.max(1));
        while rest.len() > stride {
            let Some(pos) = rest[stride..].iter().position(|&b| b == b'S') else {
                break;
            };
            let end = stride + pos + 1;
            if end >= rest.len() {
                break;
            }
            parts.push(&rest[..=end]);
            rest = &rest[end..];
        }
        parts.push(rest);
        parts
    }

    /// Invalidate the installed blank-text marks after a fused operator run changed paint state.
    pub fn invalidate_blank(&self) {
        #[cfg(feature = "std")]
        if let Some(blank) = &self.blank {
            blank.invalidate();
        }
    }

    /// Advance past a prefix validated by a parallel reader.
    pub fn advance(&mut self, bytes: usize) {
        let r = &mut self.untyped.reader;
        r.jump(r.offset().saturating_add(bytes).min(r.len()));
    }

    /// The unread bytes from the current position to the end of this iterator's input.
    #[inline]
    pub fn remaining_data(&self) -> &'a [u8] {
        let r = &self.untyped.reader;
        r.data.get(r.offset()..).unwrap_or(&[])
    }

    /// Read a run of independently stroked coincident line segments. Leave
    /// the first different or incomplete instruction for normal dispatch.
    #[inline]
    pub fn points(&mut self, mut emit: impl FnMut(f64, f64)) -> usize {
        #[inline(always)]
        fn delimiter(r: &Reader<'_>) -> bool {
            r.peek_byte()
                .is_some_and(|b| is_white_space_character(b) || b == b'%')
        }
        fn pair(r: &mut Reader<'_>, op: u8) -> Option<(f64, f64)> {
            r.skip_white_spaces_and_comments();
            let x = Number::read_simple(r)?.as_f64();
            r.skip_white_spaces_and_comments();
            let y = Number::read_simple(r)?.as_f64();
            r.skip_white_spaces_and_comments();
            (r.read_byte()? == op && delimiter(r)).then_some((x, y))
        }
        fn op(r: &mut Reader<'_>, c: u8) -> bool {
            r.skip_white_spaces_and_comments();
            r.read_byte() == Some(c) && delimiter(r)
        }
        let mut count = 0;
        let mut r = self.untyped.reader.clone();
        while let Some(p) = pair(&mut r, b'm') {
            let mut q = r.clone();
            let mut ok = pair(&mut q, b'l') == Some(p) && op(&mut q, b'S');
            if !ok {
                let mut qh = r.clone();
                ok = op(&mut qh, b'h') && op(&mut qh, b'S');
                if ok {
                    q = qh;
                }
            }
            if !ok {
                break;
            }
            self.untyped.reader.jump(q.offset());
            count += 1;
            emit(p.0, p.1);
            r = q;
        }
        count
    }

    /// Read a run of independently stroked, non-degenerate straight line
    /// segments written as x0 y0 m x1 y1 l S. Calls emit for each complete
    /// segment; returning false stops before consuming that segment. Stops
    /// at a zero-length segment, a different operator or an incomplete tail.
    /// Returns the number consumed and the last segment's endpoints, and
    /// advances the iterator past the consumed instructions.
    #[inline]
    pub fn stroke_segments(
        &mut self,
        mut emit: impl FnMut(f64, f64, f64, f64) -> bool,
    ) -> (usize, Option<StrokeSegment>) {
        #[inline(always)]
        fn delimiter(r: &Reader<'_>) -> bool {
            r.peek_byte()
                .is_some_and(|b| is_white_space_character(b) || b == b'%')
        }
        fn pair(r: &mut Reader<'_>, op: u8) -> Option<(f64, f64)> {
            r.skip_white_spaces_and_comments();
            let x = Number::read_simple(r)?.as_f64();
            r.skip_white_spaces_and_comments();
            let y = Number::read_simple(r)?.as_f64();
            r.skip_white_spaces_and_comments();
            (r.read_byte()? == op && delimiter(r)).then_some((x, y))
        }
        fn stroke_op(r: &mut Reader<'_>) -> bool {
            r.skip_white_spaces_and_comments();
            r.read_byte() == Some(b'S') && delimiter(r)
        }
        let mut r = self.untyped.reader.clone();
        let mut count = 0usize;
        let mut last = None;
        loop {
            let mut q = r.clone();
            let Some((x0, y0)) = pair(&mut q, b'm') else {
                break;
            };
            let Some((x1, y1)) = pair(&mut q, b'l') else {
                break;
            };
            if !stroke_op(&mut q) {
                break;
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            if !emit(x0, y0, x1, y1) {
                break;
            }
            count += 1;
            last = Some(((x0, y0), (x1, y1)));
            r = q;
        }
        if count > 0 {
            self.untyped.reader.jump(r.offset());
        }
        (count, last)
    }

    /// A block boundary may bisect any operand, escape or operator. Commit
    /// only instructions whose operator has a following delimiter.
    pub fn next_complete(&mut self, last: bool) -> Option<TypedInstruction<'_, 'a>> {
        let op = Self::complete(&mut self.untyped, last);
        #[cfg(feature = "std")]
        if let (Some(blank), Some(op)) = (&self.blank, &op) {
            blank.read(op);
        }
        op
    }

    fn complete<'s>(u: &'s mut UntypedIter<'a>, last: bool) -> Option<TypedInstruction<'s, 'a>> {
        let start = u.reader.offset();
        if !last && let Some(op) = numeric(&mut u.reader) {
            return Some(op);
        }
        u.stack.clear();
        let op = read_instruction(&mut u.reader, &mut u.stack);
        // BI without its terminating EI may leave the reader at ID, in
        // the payload rather than at EOF. Never dispatch those bytes as
        // content. The full decoder handles inline images and recovery.
        if !last && (op.is_none() || u.reader.at_end() || op.as_deref() == Some(&b"BI"[..])) {
            u.reader.jump(start);
            return None;
        }
        u.operator = op;
        let op = Instruction {
            operands: &u.stack,
            operator: u.operator.as_ref()?,
        };

        // TODO: Explore whether dispatching can be made more efficient.
        match TypedInstruction::dispatch(&op) {
            Some(op) => Some(op),
            // In case this returns `None`, the content stream is invalid. In case a path-drawing
            // operator was used, let's abort completely, otherwise we might end up drawing random stuff.
            // However, for other operators it could be worth it to just skip it but keep attempting
            // to read other content operators.
            None => {
                if [
                    &b"m"[..],
                    &b"l"[..],
                    &b"c"[..],
                    &b"v"[..],
                    &b"y"[..],
                    &b"h"[..],
                    &b"re"[..],
                ]
                .contains(&op.operator.0.deref())
                {
                    None
                } else {
                    Some(TypedInstruction::Fallback(op.operator))
                }
            }
        }
    }
}

/// An instruction (= operator and its operands) in a content stream.
#[derive(Debug)]
pub struct Instruction<'b, 'a> {
    /// The stack containing the operands.
    pub operands: &'b Stack<'a>,
    /// The actual operator.
    pub operator: &'b Operator<'a>,
}

impl<'b, 'a> Instruction<'b, 'a> {
    /// An iterator over the operands of the instruction.
    pub fn operands(&self) -> OperandIterator<'b, 'a> {
        OperandIterator::new(self.operands)
    }
}

/// A stack holding the arguments of an operator.
#[derive(Clone, PartialEq)]
pub struct Stack<'a> {
    // TODO: Explore using an object pool to avoid repeatedly
    // allocating/deallocating objects.
    data: Vec<Object<'a>>,
}

impl<'a> Default for Stack<'a> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> Stack<'a> {
    /// Create a new, empty stack.
    pub fn new() -> Self {
        Self { data: Vec::new() }
    }

    fn push(&mut self, operand: Object<'a>) -> Option<()> {
        if self.data.len() >= OPERANDS_THRESHOLD {
            return None;
        }

        self.data.push(operand);
        Some(())
    }

    fn clear(&mut self) {
        self.data.clear();
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn as_slice(&self) -> &[Object<'a>] {
        &self.data
    }

    fn get<'b, T>(&'b self, index: usize) -> Option<T>
    where
        T: Operand<'b, 'a>,
    {
        self.as_slice().get(index).and_then(T::from_object)
    }

    fn get_all<'b, T>(&'b self) -> Option<SmallVec<[T; INLINE_COLOR_COMPONENTS]>>
    where
        T: Operand<'b, 'a>,
    {
        let mut operands = SmallVec::new();

        for op in self.as_slice() {
            let converted = T::from_object(op)?;
            operands.push(converted);
        }

        Some(operands)
    }
}

impl Debug for Stack<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

trait Operand<'b, 'a>: Sized {
    fn from_object(object: &'b Object<'a>) -> Option<Self>;
}

impl<'b, 'a> Operand<'b, 'a> for Number {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        match object {
            Object::Number(n) => Some(*n),
            _ => None,
        }
    }
}

impl<'b, 'a> Operand<'b, 'a> for &'b object::String<'a> {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        match object {
            Object::String(s) => Some(s),
            _ => None,
        }
    }
}

impl<'b, 'a> Operand<'b, 'a> for &'b Name<'a> {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        match object {
            Object::Name(n) => Some(n),
            _ => None,
        }
    }
}

impl<'b, 'a> Operand<'b, 'a> for &'b Array<'a> {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        match object {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }
}

impl<'b, 'a> Operand<'b, 'a> for &'b Stream<'a> {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        match object {
            Object::Stream(s) => Some(s),
            _ => None,
        }
    }
}

impl<'b, 'a> Operand<'b, 'a> for &'b Object<'a> {
    fn from_object(object: &'b Object<'a>) -> Option<Self> {
        Some(object)
    }
}

/// An iterator over the operands of an operator.
pub struct OperandIterator<'b, 'a> {
    stack: &'b Stack<'a>,
    cur_index: usize,
}

impl<'b, 'a> OperandIterator<'b, 'a> {
    fn new(stack: &'b Stack<'a>) -> Self {
        Self {
            stack,
            cur_index: 0,
        }
    }
}

impl<'b, 'a> Iterator for OperandIterator<'b, 'a> {
    type Item = &'b Object<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(item) = self.stack.as_slice().get(self.cur_index) {
            self.cur_index += 1;

            Some(item)
        } else {
            None
        }
    }
}

pub(crate) trait OperatorTrait<'b, 'a>: Sized {
    fn from_stack(stack: &'b Stack<'a>) -> Option<Self>;
}

mod macros {
    macro_rules! display_op {
        ($t:ident $(<$($l:lifetime),+>)?;) => {
            impl$(<$($l),+>)? core::fmt::Display for $t$(<$($l),+>)? {
                fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    f.write_str(stringify!($t))
                }
            }
        };
        ($t:ident $(<$($l:lifetime),+>)?; $first:tt $(, $field:tt)*) => {
            impl$(<$($l),+>)? core::fmt::Display for $t$(<$($l),+>)? {
                fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    f.write_str(concat!(stringify!($t), "("))?;
                    core::fmt::Display::fmt(&self.$first, f)?;
                    $(
                        f.write_str(" ")?;
                        core::fmt::Display::fmt(&self.$field, f)?;
                    )*
                    f.write_str(")")
                }
            }
        };
    }

    macro_rules! display_variadic_op {
        ($t:ident $(<$($l:lifetime),+>)?) => {
            impl$(<$($l),+>)? core::fmt::Display for $t$(<$($l),+>)? {
                fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    f.write_str(stringify!($t))?;
                    if let Some((first, rest)) = self.0.split_first() {
                        f.write_str("(")?;
                        core::fmt::Display::fmt(first, f)?;
                        for value in rest {
                            f.write_str(" ")?;
                            core::fmt::Display::fmt(value, f)?;
                        }
                        f.write_str(")")?;
                    }
                    Ok(())
                }
            }
        };
    }

    macro_rules! op_impl {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr, $n:expr, |$stack:ident : $stack_ty:ty| $body:block) => {
            impl<'b, 'a> OperatorTrait<'b, 'a> for $t$(<$($l),+>)? {
                #[inline(always)]
                fn from_stack($stack: $stack_ty) -> Option<Self> {
                    $body
                }
            }

            impl<'b, 'a> From<$t$(<$($l),+>)?> for TypedInstruction<'b, 'a> {
                fn from(value: $t$(<$($l),+>)?) -> Self {
                    TypedInstruction::$t(value)
                }
            }

            impl<'b, 'a> TryFrom<TypedInstruction<'b, 'a>> for $t$(<$($l),+>)? {
                type Error = ();

                fn try_from(value: TypedInstruction<'b, 'a>) -> core::result::Result<Self, Self::Error> {
                    match value {
                        TypedInstruction::$t(e) => Ok(e),
                        _ => Err(())
                    }
                }
            }
        };
    }

    // The `shift` parameter will always be 0 in valid PDFs. The purpose of the parameter is
    // so that in case there are garbage operands in the content stream, we prefer to use
    // the operands that are closer to the operator instead of the values at the bottom
    // of the stack.

    macro_rules! op0 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?;);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 0, |_stack: &'b Stack<'a>| {
                Some(Self)
            });
        }
    }

    macro_rules! op1 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?; 0);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 1, |stack: &'b Stack<'a>| {
                let shift = stack.len().saturating_sub(1);
                Some(Self(stack.get(0 + shift)?))
            });
        }
    }

    macro_rules! op_all {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_variadic_op!($t$(<$($l),+>)?);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, u8::MAX as usize, |stack: &'b Stack<'a>| {
                Some(Self(stack.get_all()?))
            });
        }
    }

    macro_rules! op2 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?; 0, 1);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 2, |stack: &'b Stack<'a>| {
                let shift = stack.len().saturating_sub(2);
                Some(Self(stack.get(0 + shift)?, stack.get(1 + shift)?))
            });
        }
    }

    macro_rules! op3 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?; 0, 1, 2);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 3, |stack: &'b Stack<'a>| {
                let shift = stack.len().saturating_sub(3);
                Some(Self(stack.get(0 + shift)?, stack.get(1 + shift)?,
                stack.get(2 + shift)?))
            });
        }
    }

    macro_rules! op4 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?; 0, 1, 2, 3);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 4, |stack: &'b Stack<'a>| {
               let shift = stack.len().saturating_sub(4);
            Some(Self(stack.get(0 + shift)?, stack.get(1 + shift)?,
            stack.get(2 + shift)?, stack.get(3 + shift)?))
            });
        }
    }

    macro_rules! op6 {
        ($t:ident $(<$($l:lifetime),+>)?, $e:expr) => {
            crate::content::macros::display_op!($t$(<$($l),+>)?; 0, 1, 2, 3, 4, 5);
            crate::content::macros::op_impl!($t$(<$($l),+>)?, $e, 6, |stack: &'b Stack<'a>| {
                let shift = stack.len().saturating_sub(6);
            Some(Self(stack.get(0 + shift)?, stack.get(1 + shift)?,
            stack.get(2 + shift)?, stack.get(3 + shift)?,
            stack.get(4 + shift)?, stack.get(5 + shift)?))
            });
        }
    }

    pub(crate) use display_op;
    pub(crate) use display_variadic_op;
    pub(crate) use op_all;
    pub(crate) use op_impl;
    pub(crate) use op0;
    pub(crate) use op1;
    pub(crate) use op2;
    pub(crate) use op3;
    pub(crate) use op4;
    pub(crate) use op6;
}
