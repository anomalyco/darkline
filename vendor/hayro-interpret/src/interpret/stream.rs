use super::{dispatch, text::TextRenderingMode};
use crate::{
    Context, Device, DrawProps, StrokeProps,
    color::{ColorSpace, FillBytesResult},
    font::{FontGlyph, OutlineGlyph, UNITS_PER_EM},
};
use hayro_syntax::{
    content::{TypedIter, ops::TypedInstruction as Op},
    object::{Name, Object},
    page::Resources,
};
use kurbo::{Affine, BezPath, PathEl};
use smallvec::smallvec;

/// A transactional, immediate paint target. Returning false discards the
/// whole pass; the caller must then use ordinary interpretation.
pub trait StreamDevice<'a>: Device<'a> {
    /// Whether the device can still accept this stream.
    fn supported(&self) -> bool;
    /// Consume independent point strokes under a common graphics state.
    fn points(&mut self, ops: &mut TypedIter<'_>, props: DrawProps<'a>, stroke: &StrokeProps);
    /// Consume a run of independently stroked single non-degenerate line segments.
    /// Returns the number consumed and the last segment's start and end points.
    fn short_strokes(
        &mut self,
        ops: &mut TypedIter<'_>,
        props: DrawProps<'a>,
        stroke: &StrokeProps,
    ) -> (usize, kurbo::Point, kurbo::Point) {
        let _ = (ops, props, stroke);
        (0, kurbo::Point::ZERO, kurbo::Point::ZERO)
    }
    /// Accumulate complete subpaths into one pending nonzero stroke mask.
    fn stroke_chunk(&mut self, path: &BezPath, props: DrawProps<'a>, stroke: &StrokeProps) -> bool;
    /// Consume closed stroked subpaths directly from a decoded block, accumulating their
    /// coverage into the pending nonzero stroke mask. Returns the consumed bytes and the
    /// last closed subpath's start and current point, or `None` to abort the streaming pass.
    fn stroke_bytes(
        &mut self,
        buf: &std::sync::Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        props: DrawProps<'a>,
        stroke: &StrokeProps,
    ) -> Option<(usize, kurbo::Point, kurbo::Point)> {
        let _ = (buf, range, props, stroke);
        Some((0, kurbo::Point::ZERO, kurbo::Point::ZERO))
    }
    /// Consume a run of opaque device-gray/device-RGB filled paths directly from a decoded
    /// block. Returns `None` when the device cannot handle these fills speculatively.
    fn fill_bytes(
        &mut self,
        buf: &std::sync::Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        initial_color: [u8; 4],
        initial_cs: u8,
        transform: Affine,
        x_adv_len: f64,
        y_adv_len: f64,
    ) -> Option<FillBytesResult> {
        let _ = (buf, range, initial_color, initial_cs, transform, x_adv_len, y_adv_len);
        None
    }
    /// Consume a run of blank positioned text objects directly from a decoded block.
    /// Returns the consumed bytes and the last committed object's text matrix, or
    /// `None` to fall back to ordinary iteration.
    fn blank_text_bytes(
        &mut self,
        buf: &std::sync::Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        font: &[u8],
        runs: &[(u32, [u64; 4], [u64; 4])],
    ) -> Option<(usize, f32, [f64; 6])> {
        let _ = (buf, range, font, runs);
        None
    }
    /// Consume a run of visible positioned text objects directly from a decoded block.
    /// Returns the consumed bytes, last font size, last line matrix and last text
    /// matrix, or `None` to fall back to ordinary iteration.
    #[allow(clippy::too_many_arguments)]
    fn visible_text_bytes(
        &mut self,
        buf: &std::sync::Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        font: &[u8],
        letters: &[Option<(u128, Affine, f32)>],
        blank_runs: &[(u32, [u64; 4], [u64; 4])],
        transform: Affine,
        color: [u8; 4],
    ) -> Option<(usize, f32, Affine, Affine)> {
        let _ = (buf, range, font, letters, blank_runs, transform, color);
        None
    }
    /// Draw simple horizontal text using reusable metrics and outlines.
    fn glyph(&mut self, glyph: &OutlineGlyph, id: u128, transform: Affine, color: [u8; 4]);
}

/// Interpretation state for one page. Only the unfinished instruction is
/// retained across decode buffers; graphics and text state live in Context.
#[derive(Default)]
pub struct ContentStream {
    pending: Vec<u8>,
    started: bool,
    command_tail: bool,
    stroking: bool,
    in_fill_run: bool,
    font: Option<Vec<u8>>,
    letters: Vec<Option<Letter>>,
    /// Per-byte (glyph id, fit, advance width), parallel to `letters`.
    letter_metrics: Vec<Option<(u128, Affine, f32)>>,
    /// The solid fill colour last resolved for `show`, kept while no operator can change it.
    fill_color: Option<[u8; 4]>,
    /// Remaining visible-text probe skips before trying the parallel text reader again.
    visible_text_cooldown: u8,
}

struct Letter {
    id: u128,
    glyph: OutlineGlyph,
    fit: Affine,
    width: f32,
}

enum RunEnd {
    Done(usize),
    Tail(usize),
    Abort,
}

impl ContentStream {
    /// Continue a page on a decoded block or finish it with an empty block.
    /// Use a fresh context and discard it together with the device on failure.
    pub fn push<'a>(
        &mut self,
        block: &[u8],
        resources: &Resources<'a>,
        ctx: &mut Context<'a>,
        device: &mut impl StreamDevice<'a>,
    ) -> bool {
        if !self.started {
            ctx.save_state();
            self.fill_color = None;
            self.in_fill_run = false;
            self.visible_text_cooldown = 0;
            self.started = true;
        }
        if self.command_tail {
            if self.pending.len() + block.len() > hayro_syntax::content::stream::BLOCK_SIZE {
                return false;
            }
            self.pending.extend_from_slice(block);
            return true;
        }
        let last = block.is_empty();
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(block);
        let outcome = self.run(&buf, 0, None, 0, last, false, resources, ctx, device);
        match outcome {
            RunEnd::Abort => false,
            RunEnd::Tail(off) => {
                if buf.len().saturating_sub(off) > hayro_syntax::content::stream::BLOCK_SIZE {
                    return false;
                }
                buf.drain(..off);
                self.pending = buf;
                self.command_tail = true;
                true
            }
            RunEnd::Done(consumed) => {
                if last {
                    return !self.stroking && device.supported();
                }
                if consumed == 0 && buf.len() >= hayro_syntax::content::stream::BLOCK_SIZE {
                    return false;
                }
                buf.drain(..consumed);
                self.pending = buf;
                true
            }
        }
    }

    /// Continue a page on an owned decoded block, avoiding a copy of its bytes.
    /// The decoded bytes are `block[prefix..prefix + filled]`. Returns whether
    /// the pass may continue and the block's buffer unless the caller should
    /// drop it (either way, a shared allocation keeps it alive).
    #[allow(clippy::too_many_arguments)]
    pub fn push_owned<'a>(
        &mut self,
        mut block: Vec<u8>,
        prefix: usize,
        filled: usize,
        resources: &Resources<'a>,
        ctx: &mut Context<'a>,
        device: &mut impl StreamDevice<'a>,
    ) -> (bool, Vec<u8>) {
        if !self.started {
            ctx.save_state();
            self.fill_color = None;
            self.in_fill_run = false;
            self.visible_text_cooldown = 0;
            self.started = true;
        }
        if self.command_tail {
            if self.pending.len() + filled > hayro_syntax::content::stream::BLOCK_SIZE {
                return (false, block);
            }
            self.pending.extend_from_slice(&block[prefix..prefix + filled]);
            return (true, block);
        }
        if self.pending.len() > prefix {
            let ok = self.push(&block[prefix..prefix + filled], resources, ctx, device);
            return (ok, block);
        }
        let plen = self.pending.len();
        let slice_start = prefix - plen;
        let slice_end = prefix + filled;
        block[slice_start..prefix].copy_from_slice(&self.pending);
        self.pending.clear();
        let arc = std::sync::Arc::new(block);
        let outcome = self.run(
            &arc[slice_start..slice_end],
            0,
            Some(&arc),
            slice_start,
            false,
            true,
            resources,
            ctx,
            device,
        );
        match outcome {
            RunEnd::Abort => {
                let block = std::sync::Arc::try_unwrap(arc).unwrap_or_default();
                (false, block)
            }
            RunEnd::Tail(off) => {
                let tail_start = slice_start + off;
                if slice_end.saturating_sub(tail_start) > hayro_syntax::content::stream::BLOCK_SIZE {
                    let block = std::sync::Arc::try_unwrap(arc).unwrap_or_default();
                    return (false, block);
                }
                self.pending.extend_from_slice(&arc[tail_start..slice_end]);
                self.command_tail = true;
                let block = std::sync::Arc::try_unwrap(arc).unwrap_or_default();
                (true, block)
            }
            RunEnd::Done(consumed) => {
                if consumed == 0 && slice_end - slice_start >= hayro_syntax::content::stream::BLOCK_SIZE {
                    let block = std::sync::Arc::try_unwrap(arc).unwrap_or_default();
                    return (false, block);
                }
                self.pending.extend_from_slice(&arc[slice_start + consumed..slice_end]);
                let block = std::sync::Arc::try_unwrap(arc).unwrap_or_default();
                (true, block)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run<'a>(
        &mut self,
        data: &[u8],
        base: usize,
        arc: Option<&std::sync::Arc<Vec<u8>>>,
        origin: usize,
        last: bool,
        speculative: bool,
        resources: &Resources<'a>,
        ctx: &mut Context<'a>,
        device: &mut impl StreamDevice<'a>,
    ) -> RunEnd {
        let mut ops = TypedIter::new(data);
        let mut offset_base = base;
        let mut fonts = super::FontResolutionCache::new();
        loop {
            // An indivisible subpath is for the ordinary band renderer.
            if !device.supported()
                || size_of_val(ctx.path().elements()) > hayro_syntax::content::stream::BLOCK_SIZE
            {
                return RunEnd::Abort;
            }
            if speculative
                && let Some(arc) = arc
                && self.stroking
                && ctx.path().elements().is_empty()
                && ctx.clip_mut().is_none()
                && ctx.stroke_props().dash_array.is_empty()
            {
                let at = offset_base + ops.offset();
                if data.len() - at >= 32 * 1024 {
                    let props = ctx.draw_props(true);
                    let stroke = ctx.stroke_props().clone();
                    match device.stroke_bytes(
                        arc,
                        (origin + at)..(origin + data.len()),
                        props,
                        &stroke,
                    ) {
                        None => return RunEnd::Abort,
                        Some((n, sub_start, last_pt)) => {
                            if n > 0 {
                                *ctx.sub_path_start_mut() = sub_start;
                                *ctx.last_point_mut() = last_pt;
                                ops.advance(n);
                                continue;
                            }
                        }
                    }
                }
            }
            if speculative
                && let Some(arc) = arc
                && self.in_fill_run
                && !self.stroking
                && ctx.path().elements().is_empty()
                && ctx.clip_mut().is_none()
                && ctx.ocg_state.is_visible()
            {
                let at = offset_base + ops.offset();
                if data.len() - at >= 16 * 1024
                    && ctx.fill_paint().pattern.is_none()
                    && ctx.fill_paint().alpha == 1.0
                    && ctx.compositing().blend_mode == crate::BlendMode::Normal
                    && ctx.compositing().soft_mask.is_none()
                    && ctx.compositing().transfer_function.is_none()
                    && let Some(cs @ (1 | 3)) = ctx.fill_paint().color_space.device_kind()
                {
                    let initial_color = match self.fill_color {
                        Some(color) => (color[3] == 255).then_some(color),
                        None => {
                            let props = ctx.draw_props(false);
                            match &props.paint {
                                crate::Paint::Color(paint) => {
                                    let color = paint.to_rgba().to_rgba8();
                                    (color[3] == 255).then_some(color)
                                }
                                _ => None,
                            }
                        }
                    };
                    if let Some(initial_color) = initial_color {
                        self.fill_color = Some(initial_color);
                        let transform = ctx.ctm();
                        let (x_adv, y_adv) = crate::util::x_y_advances(&transform);
                        if let Some(res) = device.fill_bytes(
                            arc,
                            (origin + at)..(origin + data.len()),
                            initial_color,
                            cs,
                            transform,
                            x_adv.length(),
                            y_adv.length(),
                        ) && res.consumed > 0
                        {
                            if res.color_changed {
                                let paint = ctx.fill_paint_mut();
                                paint.pattern = None;
                                if res.end_cs == 3 {
                                    paint.color_space = ColorSpace::device_rgb();
                                    paint.color = smallvec![
                                        res.end_components[0],
                                        res.end_components[1],
                                        res.end_components[2]
                                    ];
                                } else {
                                    paint.color_space = ColorSpace::device_gray();
                                    paint.color = smallvec![res.end_components[0]];
                                }
                                self.fill_color = Some(res.end_rgba);
                                self.visible_text_cooldown = 0;
                                ops.invalidate_blank();
                            }
                            ops.advance(res.consumed);
                            continue;
                        }
                    }
                }
            }
            if !self.stroking
                && let Some(font) = &self.font
            {
                if let Some((size, matrix, text)) = ops.positioned_text(font) {
                    let bytes = text.as_bytes();
                    if bytes.is_empty() {
                        if ctx.fill_paint().pattern.is_some() || ctx.text_state().font.is_none() {
                            return RunEnd::Abort;
                        }
                        let at = offset_base + ops.offset();
                        let skipped = if speculative
                            && let Some(arc) = arc
                            && data.len() - at >= 32 * 1024
                            && let Some(runs) = ops.blank_all_marks(font)
                        {
                            match device.blank_text_bytes(
                                arc,
                                (origin + at)..(origin + data.len()),
                                font,
                                &runs,
                            ) {
                                Some((n, last_size, last_matrix)) if n > 0 => {
                                    ops.advance(n);
                                    Some((last_size, last_matrix))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some((last_size, last_matrix)) = skipped {
                            let state = ctx.text_state_mut();
                            state.font_size = last_size;
                            state.text_matrix = Affine::new(last_matrix);
                            state.text_line_matrix = state.text_matrix;
                            continue;
                        }
                        let (size, matrix) = ops
                            .skip_blank_positioned_texts(font)
                            .unwrap_or((size, matrix));
                        let state = ctx.text_state_mut();
                        state.font_size = size;
                        state.text_matrix = Affine::new(matrix);
                        state.text_line_matrix = state.text_matrix;
                        continue;
                    }
                    let state = ctx.text_state_mut();
                    state.font_size = size;
                    state.text_matrix = Affine::new(matrix);
                    state.text_line_matrix = state.text_matrix;
                    if !self.show(bytes, ctx, device) {
                        return RunEnd::Abort;
                    }
                    let at = offset_base + ops.offset();
                    if self.visible_text_cooldown > 0 {
                        self.visible_text_cooldown -= 1;
                    } else if speculative
                        && let Some(arc) = arc
                        && let Some(color) = self.fill_color
                        && color[3] == 255
                        && data.len() - at >= 16 * 1024
                        && let Some(font) = self.font.as_deref()
                    {
                        let eligible = {
                            let state = ctx.text_state();
                            state.char_space == 0.0
                                && state.word_space == 0.0
                                && state.horizontal_scaling == 100.0
                                && state.rise == 0.0
                                && matches!(state.render_mode, TextRenderingMode::Fill)
                        };
                        if eligible {
                            let blank_runs = ops.blank_all_marks(font).unwrap_or_default();
                            if device.supported()
                                && let Some((n, last_size, last_line_matrix, last_text_matrix)) =
                                    device.visible_text_bytes(
                                        arc,
                                        (origin + at)..(origin + data.len()),
                                        font,
                                        &self.letter_metrics,
                                        &blank_runs,
                                        ctx.ctm(),
                                        color,
                                    )
                                && n > 0
                            {
                                let state = ctx.text_state_mut();
                                state.font_size = last_size;
                                state.text_line_matrix = last_line_matrix;
                                state.text_matrix = last_text_matrix;
                                ops.advance(n);
                            } else {
                                self.visible_text_cooldown = 8;
                            }
                        }
                    }
                    continue;
                }
            }
            let start = offset_base + ops.offset();
            let Some(op) = ops.next_complete(last) else {
                // Invalid path operators stop the normal iterator. Never
                // recover by resuming in the middle of such a path.
                if !last && offset_base + ops.offset() != start {
                    return RunEnd::Abort;
                }
                break;
            };
            if self.stroking
                && (!matches!(
                    &op,
                    Op::MoveTo(_)
                        | Op::RectPath(_)
                        | Op::LineTo(_)
                        | Op::ClosePath(_)
                        | Op::CubicTo(_)
                        | Op::CubicStartTo(_)
                        | Op::CubicEndTo(_)
                        | Op::StrokePath(_)
                ) || (ctx.path().elements().is_empty()
                    && matches!(
                        &op,
                        Op::LineTo(_)
                            | Op::CubicTo(_)
                            | Op::CubicStartTo(_)
                            | Op::CubicEndTo(_)
                    )))
            {
                return RunEnd::Abort;
            }
            if matches!(&op, Op::MoveTo(_) | Op::RectPath(_)) {
                let threshold = if speculative {
                    16 * 1024
                } else {
                    hayro_syntax::content::stream::BLOCK_SIZE / 2
                };
                if size_of_val(ctx.path().elements()) >= threshold {
                    // A moveto finishes the preceding subpath. Speculate on
                    // an undashed stroke, but apply no paint until S. A fill,
                    // clip or state change instead restarts from the source.
                    if ctx.clip_mut().is_some()
                        || !ctx.stroke_props().dash_array.is_empty()
                        || !device.stroke_chunk(
                            ctx.path(),
                            ctx.draw_props(true),
                            ctx.stroke_props(),
                        )
                    {
                        return RunEnd::Abort;
                    }
                    self.stroking = true;
                    ctx.path_mut().truncate(0);
                    if speculative {
                        drop(op);
                        ops = TypedIter::new(&data[start..]);
                        offset_base = start;
                        continue;
                    }
                }
            }
            let keeps_fill_run = matches!(
                &op,
                Op::MoveTo(_)
                    | Op::RectPath(_)
                    | Op::LineTo(_)
                    | Op::CubicTo(_)
                    | Op::CubicStartTo(_)
                    | Op::CubicEndTo(_)
                    | Op::ClosePath(_)
                    | Op::FillPathNonZero(_)
                    | Op::FillPathNonZeroCompatibility(_)
                    | Op::FillPathEvenOdd(_)
                    | Op::NonStrokeColorDeviceGray(_)
                    | Op::NonStrokeColorDeviceRgb(_)
                    | Op::NonStrokeColorCmyk(_)
                    | Op::NonStrokeColor(_)
                    | Op::NonStrokeColorNamed(_)
                    | Op::ColorSpaceNonStroke(_)
            );
            if !keeps_fill_run {
                self.in_fill_run = false;
            }
            let is_fill = matches!(
                &op,
                Op::FillPathNonZero(_)
                    | Op::FillPathNonZeroCompatibility(_)
                    | Op::FillPathEvenOdd(_)
            );
            match &op {
                Op::Fallback(name) if name.as_ref() == b"BI" => return RunEnd::Abort,
                Op::InlineImage(_)
                | Op::XObject(_)
                | Op::Shading(_)
                | Op::SetGraphicsState(_)
                | Op::BeginMarkedContentWithProperties(_)
                | Op::TextRenderingMode(_) => return RunEnd::Abort,
                Op::RestoreState(_) => self.font = None,
                Op::MoveTo(_) | Op::RectPath(_) => {}
                // The normal opaque batch ends on a stroked rectangle. Keep
                // that boundary: subsequent text is tinted by the command
                // renderer, with different rounding at antialiased edges.
                Op::StrokePath(_) | Op::CloseAndStrokePath(_)
                    if !self.stroking && crate::context::path_as_rect(ctx.path()).is_some() =>
                {
                    return RunEnd::Tail(start);
                }
                Op::StrokePath(_) => {
                    let point = match ctx.path().elements() {
                        [PathEl::MoveTo(p), PathEl::LineTo(_)] => p == ctx.last_point(),
                        [PathEl::MoveTo(p), PathEl::ClosePath] => p == ctx.last_point(),
                        _ => false,
                    } && ctx.stroke_props().dash_array.is_empty();
                    let segment = matches!(
                        ctx.path().elements(),
                        [PathEl::MoveTo(p), PathEl::LineTo(_)]
                            if p == ctx.sub_path_start() && p != ctx.last_point()
                    ) && ctx.stroke_props().dash_array.is_empty();
                    if !keeps_fill_color(&op) {
                        self.fill_color = None;
                        self.visible_text_cooldown = 0;
                    }
                    dispatch(op, resources, ctx, device, &mut fonts);
                    self.stroking = false;
                    if device.supported() && ctx.ocg_state.is_visible() {
                        if point {
                            device.points(&mut ops, ctx.draw_props(true), ctx.stroke_props());
                        } else if segment {
                            let (n, start, end) = device.short_strokes(
                                &mut ops,
                                ctx.draw_props(true),
                                ctx.stroke_props(),
                            );
                            if n > 0 {
                                *ctx.sub_path_start_mut() = start;
                                *ctx.last_point_mut() = end;
                            }
                        }
                    }
                    continue;
                }
                Op::TextFont(t) => {
                    let name = t.0;
                    if self.font.as_deref() == Some(t.0.as_ref()) {
                        ctx.text_state_mut().font_size = t.1.as_f32();
                        continue;
                    }
                    let simple = resources
                        .get_font(t.0)
                        .and_then(|d| d.get::<Name<'_>>(b"Subtype"))
                        .is_some_and(|s| matches!(s.as_ref(), b"Type1" | b"TrueType"));
                    if !simple {
                        return RunEnd::Tail(start);
                    }
                    self.font = None;
                    self.visible_text_cooldown = 0;
                    if !keeps_fill_color(&op) {
                        self.fill_color = None;
                    }
                    dispatch(op, resources, ctx, device, &mut fonts);
                    if let Some(dict) = &ctx.text_state().font_dict
                        && matches!(
                            dict.get::<Name<'_>>(b"Subtype").as_deref(),
                            Some(b"Type1" | b"TrueType")
                        )
                        && matches!(
                            ctx.text_state().font,
                            Some(super::state::TextStateFont::Font(_))
                        )
                    {
                        self.font = Some(name.to_vec());
                        self.letters.clear();
                        self.letters.resize_with(256, || None);
                        self.letter_metrics.clear();
                        self.letter_metrics.resize_with(256, || None);
                    }
                    continue;
                }
                Op::ShowText(s) if self.font.is_some() => {
                    if !self.show(s.0.as_bytes(), ctx, device) {
                        return RunEnd::Abort;
                    }
                    continue;
                }
                Op::ShowTexts(s) if self.font.is_some() => {
                    for obj in s.0.iter::<Object<'_>>() {
                        match obj {
                            Object::String(text) => {
                                if !self.show(text.as_bytes(), ctx, device) {
                                    return RunEnd::Abort;
                                }
                            }
                            Object::Number(n) => ctx.text_state_mut().apply_adjustment(n.as_f32()),
                            _ => {}
                        }
                    }
                    continue;
                }
                Op::ShowText(_)
                | Op::NextLineAndShowText(_)
                | Op::ShowTextWithParameters(_)
                | Op::ShowTexts(_) => return RunEnd::Tail(start),
                _ => {}
            }
            let starts_path = matches!(
                &op,
                Op::MoveTo(_)
                    | Op::LineTo(_)
                    | Op::CubicTo(_)
                    | Op::CubicStartTo(_)
                    | Op::CubicEndTo(_)
            );
            if !keeps_fill_color(&op) {
                self.fill_color = None;
                self.visible_text_cooldown = 0;
            }
            dispatch(op, resources, ctx, device, &mut fonts);
            if is_fill {
                self.in_fill_run = true;
            }
            if starts_path && !last && !ctx.path().elements().is_empty() {
                let abs = offset_base + ops.offset();
                let n = segments(&data[abs..], ctx);
                ops.advance(n);
            }
        }
        RunEnd::Done(offset_base + ops.offset())
    }

    /// Whether a command-rendered suffix remains after decoding.
    pub fn has_tail(&self) -> bool {
        self.command_tail
    }

    /// Continue from the first unbatched operator, with the same graphics
    /// stack and unfinished path, after committing the streamed surface.
    pub fn finish<'a>(
        self,
        resources: &Resources<'a>,
        ctx: &mut Context<'a>,
        device: &mut impl Device<'a>,
    ) {
        if !self.command_tail {
            return;
        }
        let mut ops = TypedIter::new(&self.pending);
        let mut fonts = super::FontResolutionCache::new();
        while let Some(op) = ops.next() {
            dispatch(op, resources, ctx, device, &mut fonts);
        }
        while ctx.num_states() > 1 {
            ctx.restore_state(device);
        }
    }

    fn show<'a>(
        &mut self,
        bytes: &[u8],
        ctx: &mut Context<'a>,
        device: &mut impl StreamDevice<'a>,
    ) -> bool {
        // A fused run may already be proven blank at every phase. Keep
        // the same font/paint eligibility without cloning a graphics state.
        if bytes.is_empty() {
            return ctx.fill_paint().pattern.is_none() && ctx.text_state().font.is_some();
        }
        let color = match self.fill_color {
            Some(color) => color,
            None => {
                let props = ctx.draw_props(false);
                let crate::Paint::Color(paint) = &props.paint else {
                    return false;
                };
                let color = paint.to_rgba().to_rgba8();
                self.fill_color = Some(color);
                color
            }
        };
        let transform = ctx.ctm();
        let state = ctx.text_state_mut();
        debug_assert!(matches!(state.render_mode, TextRenderingMode::Fill));
        let Some(font) = &state.font else {
            return false;
        };
        let temp = Affine::new([
            state.font_size as f64 * (state.horizontal_scaling / 100.0) as f64,
            0.0,
            0.0,
            state.font_size as f64,
            0.0,
            state.rise as f64,
        ]);
        let unit_scale = Affine::scale(1. / f64::from(UNITS_PER_EM));
        let hscale = state.horizontal_scaling / 100.;
        for &b in bytes {
            let code = u32::from(b);
            let index = usize::from(b);
            let slot = &mut self.letters[index];
            if slot.is_none() {
                let id = font.map_code(code);
                let FontGlyph::Outline(glyph) = font.glyph(id, code) else {
                    return false;
                };
                let cache_id = glyph.identifier().cache_key();
                let fit = font.glyph_fit(id, code);
                let width = font.code_advance(code).x as f32;
                *slot = Some(Letter {
                    id: cache_id,
                    glyph,
                    fit,
                    width,
                });
                self.letter_metrics[index] = Some((cache_id, fit, width));
            }
            let letter = slot.as_ref().unwrap();
            let t = (state.text_matrix * temp) * unit_scale * letter.fit;
            device.glyph(&letter.glyph, letter.id, transform * t, color);
            let word = if b == 32 { state.word_space } else { 0. };
            let dx =
                (letter.width / UNITS_PER_EM * state.font_size + state.char_space + word) * hscale;
            state.text_matrix *= Affine::translate((f64::from(dx), 0.));
        }
        true
    }
}

/// Whether an operator can leave the fill colour `show` resolves unchanged. Everything else
/// invalidates the cached colour.
fn keeps_fill_color(op: &Op<'_, '_>) -> bool {
    use Op::*;
    matches!(
        op,
        SaveState(_)
            | Transform(_)
            | LineWidth(_)
            | LineCap(_)
            | LineJoin(_)
            | MiterLimit(_)
            | DashPattern(_)
            | RenderingIntent(_)
            | FlatnessTolerance(_)
            | MoveTo(_)
            | LineTo(_)
            | CubicTo(_)
            | CubicStartTo(_)
            | CubicEndTo(_)
            | ClosePath(_)
            | RectPath(_)
            | StrokePath(_)
            | CloseAndStrokePath(_)
            | FillPathNonZero(_)
            | FillPathNonZeroCompatibility(_)
            | FillPathEvenOdd(_)
            | FillAndStrokeNonZero(_)
            | FillAndStrokeEvenOdd(_)
            | CloseFillAndStrokeNonZero(_)
            | CloseFillAndStrokeEvenOdd(_)
            | EndPath(_)
            | ClipNonZero(_)
            | ClipEvenOdd(_)
            | StrokeColor(_)
            | StrokeColorDeviceGray(_)
            | StrokeColorDeviceRgb(_)
            | StrokeColorCmyk(_)
            | CharacterSpacing(_)
            | WordSpacing(_)
            | HorizontalScaling(_)
            | TextLeading(_)
            | TextFont(_)
            | TextRenderingMode(_)
            | TextRise(_)
            | BeginText(_)
            | EndText(_)
            | NextLine(_)
            | NextLineAndSetLeading(_)
            | SetTextMatrix(_)
            | NextLineUsingLeading(_)
            | ShowText(_)
            | NextLineAndShowText(_)
            | ShowTextWithParameters(_)
            | ShowTexts(_)
            | ColorGlyph(_)
            | ShapeGlyph(_)
            | BeginCompatibility(_)
            | EndCompatibility(_)
            | MarkedContentPoint(_)
            | BeginMarkedContent(_)
            | EndMarkedContent(_)
    )
}

// After a moveto the common case is a long run of numeric path segments.
// Keep the current point in the loop and append directly to the existing path.
// Commit only complete, whitespace-delimited segments. The typed iterator
// handles comments, odd numbers, malformed arities and split instructions.
fn segments(data: &[u8], ctx: &mut Context<'_>) -> usize {
    use kurbo::Point;

    #[inline(always)]
    fn space(b: u8) -> bool {
        matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
    }

    #[inline(always)]
    fn skip(s: &mut &[u8]) -> Option<u8> {
        while space(*s.first()?) {
            *s = &s[1..];
        }
        s.first().copied()
    }

    #[inline(always)]
    fn digits(s: &mut &[u8], mut value: u64) -> u64 {
        // With four ASCII digits, adding 0x46 and subtracting 0x30
        // both leave each high bit clear. Combine two digit pairs at once.
        while let Some(group) = s.first_chunk::<4>() {
            let v = u32::from_le_bytes(*group);
            if ((v.wrapping_add(0x46464646) | v.wrapping_sub(0x30303030)) & 0x80808080) != 0 {
                break;
            }
            let d = v - 0x30303030;
            let pairs = (d.wrapping_mul(10) + (d >> 8)) & 0x00ff00ff;
            value = value
                .wrapping_mul(10000)
                .wrapping_add(u64::from((pairs & 255) * 100 + (pairs >> 16)));
            *s = &s[4..];
        }
        while let Some(&b @ b'0'..=b'9') = s.first() {
            value = value.wrapping_mul(10).wrapping_add(u64::from(b - b'0'));
            *s = &s[1..];
        }
        value
    }

    #[inline(always)]
    fn number(s: &mut &[u8]) -> Option<f64> {
        let sign = skip(s)?;
        if sign == b'-' || sign == b'+' {
            *s = &s[1..];
        }
        let start = s.len();
        let mut mantissa = digits(s, 0);
        let whole = start - s.len();
        let decimal = s.first() == Some(&b'.');
        let mut places = 0;
        if decimal {
            *s = &s[1..];
            let dot = s.len();
            mantissa = digits(s, mantissa);
            places = dot - s.len();
        }
        // Match Number::read_simple, including integer vs real negative zero.
        if !(1..=18).contains(&(whole + places)) || !space(*s.first()?) {
            return None;
        }
        let divisor = [
            1., 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
            1e16, 1e17, 1e18,
        ][places];
        let v = mantissa as f64 / divisor;
        Some(if sign == b'-' && (decimal || mantissa != 0) {
            -v
        } else {
            v
        })
    }

    #[inline(always)]
    fn point(s: &mut &[u8]) -> Option<Point> {
        Some(Point::new(number(s)?, number(s)?))
    }

    let mut last = *ctx.last_point();
    let mut start = *ctx.sub_path_start();
    let path = ctx.path_mut();
    let mut committed = data;
    let mut s = data;
    while size_of_val(path.elements()) <= hayro_syntax::content::stream::BLOCK_SIZE {
        if skip(&mut s) == Some(b'h') && s.get(1).is_some_and(|b| space(*b)) {
            if path.elements().last() != Some(&PathEl::ClosePath) && !path.elements().is_empty() {
                path.close_path();
                last = start;
            }
            s = &s[1..];
            committed = s;
            continue;
        }
        let Some(a) = point(&mut s) else { break };
        let mut op = skip(&mut s);
        if op == Some(b'l') && s.get(1).is_some_and(|b| space(*b)) {
            path.line_to(a);
            last = a;
        } else if op == Some(b'm') && s.get(1).is_some_and(|b| space(*b)) {
            // Leave the chunk boundary to the speculative stroker above.
            if size_of_val(path.elements()) >= hayro_syntax::content::stream::BLOCK_SIZE / 2 {
                break;
            }
            path.move_to(a);
            start = a;
            last = a;
        } else {
            let Some(b) = point(&mut s) else { break };
            op = skip(&mut s);
            if matches!(op, Some(b'v' | b'y')) && s.get(1).is_some_and(|b| space(*b)) {
                if (op == Some(b'v') && a == b && last != b)
                    || (op == Some(b'y') && a == last && last != b)
                {
                    path.line_to(b);
                } else if op == Some(b'v') {
                    path.curve_to(last, a, b);
                } else {
                    path.curve_to(a, b, b);
                }
                last = b;
            } else {
                let Some(c) = point(&mut s) else { break };
                if skip(&mut s) != Some(b'c') || !s.get(1).is_some_and(|b| space(*b)) {
                    break;
                }
                if ((a == last && b == c) || (a == c && b == last)) && last != c {
                    path.line_to(c);
                } else {
                    path.curve_to(a, b, c);
                }
                last = c;
            }
        }
        s = &s[1..];
        committed = s;
    }
    *ctx.sub_path_start_mut() = start;
    *ctx.last_point_mut() = last;
    data.len() - committed.len()
}
