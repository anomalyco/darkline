//! Display lists: a page interpreted once at a scale, kept as drawing operations with their
//! device-space bounds, then replayed for any tile, skipping what the tile doesn't touch.
//!
//! Interpreting a heavy page (a USGS map: about 1 M path segments) costs tens of milliseconds;
//! without a list every tile paid it again. Recording happens after hayro's own logic (fonts,
//! colour, images decoded and resampled, glyph bitmaps cached), so a replay is only
//! rasterisation. A list is tied to its scale where hinting or image resampling depend on it;
//! one that isn't serves larger scales too (`DisplayList::serves`).

use super::canvas::Canvas;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::filter_effects::Filter;
use vello_cpu::kurbo::{Affine, BezPath, Cap, Join, PathEl, Point, Rect, Shape, Stroke};
use vello_cpu::peniko::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{BlendMode, Fill};
use vello_cpu::{ImageSource, Mask, PaintType, Pixmap, RenderSettings, Resources, Tint};

#[derive(Clone)]
enum Op {
    Transform(Affine),
    FillRule(Fill),
    /// Most paints, inline. Others (gradients, images: 160 bytes) and strokes are boxed so an
    /// item takes 96 bytes, not 200 (a map's list: 428k items).
    Solid(AlphaColor<Srgb>),
    Paint(Box<PaintType>),
    PaintTransform(Affine),
    /// A native gradient's paint transform (`Canvas::set_gradient_transform`).
    GradientTransform(Box<(Affine, Affine)>),
    Stroke(Box<Stroke>),
    /// A stroke worked out for the transform it's replayed with (`Canvas::set_stroke_spec`).
    StrokeSpec(Box<super::path::StrokeSpec>),
    Blend(BlendMode),
    Tint(Option<Tint>),
    Aliasing(Option<u8>),
    ResetMask,
    ResetFilter,
    TakeState,
    Fill(u32),
    /// A single-segment stroke filled as its outline (`Fill`'s), and the segment's ends, to make
    /// the outline again at another scale (its width can be the minimum for this one).
    FillSegment(u32, [Point; 2]),
    StrokePath(u32),
    FillRect(Rect),
    /// A glyph, drawn as recorded at the list's scale or from its outline at another.
    Glyph(Box<GlyphOp>),
    PushClipPath(u32),
    PushClipRect(Rect),
    PopClip,
    PushLayer { clip: Option<u32>, blend: Option<BlendMode>, opacity: Option<f32>, filter: Option<Filter> },
    PopLayer,
}

/// Items per chunk of the spatial index built over a finished list (see `Chunk`).
const CHUNK: usize = 512;

/// A transform in the recorded stream: the renderer's default, an `Op::Transform` item, or a
/// value a glyph visit left behind (only `DisplayList::visit` produces those).
#[derive(Clone, Copy, Default, PartialEq)]
enum TransformRef {
    #[default]
    Default,
    Item(u32),
    Value(Affine),
}

/// The stroke in effect: a recorded `Stroke`, or a `StrokeSpec` with the transform it is
/// worked out for (the one in effect where its item sits, not where it is flushed).
#[derive(Clone, Copy, PartialEq)]
enum PendingStroke {
    Fixed(u32),
    Spec(u32, TransformRef),
}

/// The state a recording is in, as pending item indices (`None`: that field's default, never
/// set since the last `TakeState`). Replay latches state ops into this as it scans and only
/// applies what changed (`Applied`) right before an op that draws or pushes, so off-tile
/// state changes never clone a paint or stroke onto the context.
#[derive(Clone, Copy, Default)]
struct Pending {
    transform: TransformRef,
    fill: Option<u32>,
    paint: Option<u32>,
    paint_transform: Option<u32>,
    stroke: Option<PendingStroke>,
    blend: Option<u32>,
    tint: Option<u32>,
    aliasing: Option<u32>,
    mask_reset: bool,
    filter_reset: bool,
    /// A `TakeState` was latched: the context must be reset before anything is applied.
    take: bool,
}

impl Pending {
    /// Latch a `TakeState`. The CPU context's take only resets its render state, so the
    /// aliasing threshold, mask and filter survive it; a sink's `reset_state` resets all.
    fn latch_take(&mut self, visit: bool) {
        let aliasing = if visit { None } else { self.aliasing };
        let (mask_reset, filter_reset) = (self.mask_reset, self.filter_reset);
        *self = Pending { aliasing, mask_reset, filter_reset, take: true, ..Pending::default() };
    }
}

/// What a replay has actually applied to its context, mirroring `Pending`'s fields plus the
/// fields a glyph's replay overwrote (`dirty` bits: the context holds something else).
#[derive(Default)]
struct Applied {
    transform: TransformRef,
    fill: Option<u32>,
    paint: Option<u32>,
    paint_transform: Option<u32>,
    stroke: Option<PendingStroke>,
    blend: Option<u32>,
    tint: Option<u32>,
    aliasing: Option<u32>,
    dirty: u16,
}

const D_TRANSFORM: u16 = 1 << 0;
const D_PAINT: u16 = 1 << 1;
const D_PAINT_TRANSFORM: u16 = 1 << 2;
const D_TINT: u16 = 1 << 3;

/// What a flush must apply before an op reads or draws with it.
const N_TRANSFORM: u16 = 1 << 0;
const N_FILL: u16 = 1 << 1;
const N_PAINT: u16 = 1 << 2;
const N_PAINT_TRANSFORM: u16 = 1 << 3;
const N_STROKE: u16 = 1 << 4;
const N_BLEND: u16 = 1 << 5;
const N_TINT: u16 = 1 << 6;
const N_ALIASING: u16 = 1 << 7;
const N_MASK_RESET: u16 = 1 << 8;
const N_FILTER_RESET: u16 = 1 << 9;

/// Everything a fill, stroke or glyph can read; `FillSegment` at another scale also reads the
/// stroke to rebuild its outline.
const N_DRAW: u16 = N_TRANSFORM | N_FILL | N_PAINT | N_PAINT_TRANSFORM | N_BLEND | N_TINT | N_ALIASING | N_MASK_RESET | N_FILTER_RESET;
const N_STROKE_DRAW: u16 = N_TRANSFORM | N_PAINT | N_PAINT_TRANSFORM | N_STROKE | N_BLEND | N_TINT | N_ALIASING | N_MASK_RESET | N_FILTER_RESET;
const N_ALL: u16 = N_DRAW | N_STROKE;
/// Clips and layers read the geometry, fill rule and anti-aliasing threshold.
const N_GROUP: u16 = N_TRANSFORM | N_FILL | N_ALIASING | N_MASK_RESET | N_FILTER_RESET;

/// Where a chunk's `StrokeSpec` takes its transform from: the pending transform at the chunk's
/// entry, the default (a `TakeState` cleared it), or a `Transform` item in the chunk.
#[derive(Clone, Copy)]
enum ChunkTransform {
    Entry,
    Default,
    Item(u32),
}

#[derive(Clone, Copy)]
enum ChunkStroke {
    Fixed(u32),
    Spec(u32, ChunkTransform),
}

/// A run of `CHUNK` items with the union of its draws' and pushes' bounds, its group-depth
/// shape, and the latches its state ops leave behind. A tile that misses the union (and that
/// pops no executed group) skips the run whole: the latches fast-forward the pending state,
/// so no item is even looked at.
struct Chunk {
    union: Rect,
    /// Net group depth change over the chunk (pushes minus pops).
    net: i32,
    /// Lowest prefix depth change within the chunk: below `-skip_depth` it pops a group that
    /// was executed, so the chunk cannot be skipped whole.
    min_rel: i32,
    reset: bool,
    mask_reset: bool,
    filter_reset: bool,
    transform: Option<u32>,
    fill: Option<u32>,
    paint: Option<u32>,
    paint_transform: Option<u32>,
    stroke: Option<ChunkStroke>,
    blend: Option<u32>,
    tint: Option<u32>,
    /// Last `Aliasing` after the chunk's last `TakeState`; `aliasing_pre_take` the last before
    /// it (a CPU context's take keeps the aliasing threshold, a sink's reset clears it).
    aliasing: Option<u32>,
    aliasing_pre_take: Option<u32>,
}

fn build_chunks(items: &[Item]) -> Vec<Chunk> {
    let mut chunks = Vec::with_capacity(items.len().div_ceil(CHUNK));
    for slice in items.chunks(CHUNK) {
        let base = (chunks.len() * CHUNK) as u32;
        let mut c = Chunk {
            union: NOTHING,
            net: 0,
            min_rel: 0,
            reset: false,
            mask_reset: false,
            filter_reset: false,
            transform: None,
            fill: None,
            paint: None,
            paint_transform: None,
            stroke: None,
            blend: None,
            tint: None,
            aliasing: None,
            aliasing_pre_take: None,
        };
        let mut prefix: i32 = 0;
        let mut local = ChunkTransform::Entry;
        let mut aliasing_last: Option<u32> = None;
        for (j, it) in slice.iter().enumerate() {
            let i = base + j as u32;
            match &it.op {
                Op::Transform(_) => {
                    c.transform = Some(i);
                    local = ChunkTransform::Item(i);
                }
                Op::FillRule(_) => c.fill = Some(i),
                Op::Solid(_) | Op::Paint(_) => c.paint = Some(i),
                Op::PaintTransform(_) | Op::GradientTransform(_) => c.paint_transform = Some(i),
                Op::Stroke(_) => c.stroke = Some(ChunkStroke::Fixed(i)),
                Op::StrokeSpec(_) => c.stroke = Some(ChunkStroke::Spec(i, local)),
                Op::Blend(_) => c.blend = Some(i),
                Op::Tint(_) => c.tint = Some(i),
                Op::Aliasing(_) => {
                    c.aliasing = Some(i);
                    aliasing_last = Some(i);
                }
                Op::ResetMask => c.mask_reset = true,
                Op::ResetFilter => c.filter_reset = true,
                Op::TakeState => {
                    c.reset = true;
                    c.aliasing_pre_take = aliasing_last;
                    c.aliasing = None;
                    c.transform = None;
                    c.fill = None;
                    c.paint = None;
                    c.paint_transform = None;
                    c.stroke = None;
                    c.blend = None;
                    c.tint = None;
                    local = ChunkTransform::Default;
                }
                Op::Fill(_) | Op::FillSegment(..) | Op::StrokePath(_) | Op::FillRect(_) | Op::Glyph(_) => {
                    if has_extent(it.bbox) {
                        c.union = c.union.union(it.bbox);
                    }
                }
                Op::PushClipPath(_) | Op::PushClipRect(_) | Op::PushLayer { .. } => {
                    if has_extent(it.bbox) {
                        c.union = c.union.union(it.bbox);
                    }
                    prefix += 1;
                    c.net += 1;
                }
                Op::PopClip | Op::PopLayer => {
                    prefix -= 1;
                    c.net -= 1;
                    c.min_rel = c.min_rel.min(prefix);
                }
            }
        }
        chunks.push(c);
    }
    chunks
}

/// Fast-forward `pending` over a skipped chunk from its latches.
fn apply_chunk(p: &mut Pending, c: &Chunk, visit: bool) {
    let entry = p.transform;
    if c.reset {
        p.latch_take(visit);
    }
    if let Some(i) = c.transform {
        p.transform = TransformRef::Item(i);
    }
    if let Some(i) = c.fill {
        p.fill = Some(i);
    }
    if let Some(i) = c.paint {
        p.paint = Some(i);
    }
    if let Some(i) = c.paint_transform {
        p.paint_transform = Some(i);
    }
    if let Some(i) = c.blend {
        p.blend = Some(i);
    }
    if let Some(i) = c.tint {
        p.tint = Some(i);
    }
    if let Some(s) = c.stroke {
        p.stroke = Some(match s {
            ChunkStroke::Fixed(i) => PendingStroke::Fixed(i),
            ChunkStroke::Spec(i, ChunkTransform::Entry) => PendingStroke::Spec(i, entry),
            ChunkStroke::Spec(i, ChunkTransform::Default) => PendingStroke::Spec(i, TransformRef::Default),
            ChunkStroke::Spec(i, ChunkTransform::Item(t)) => PendingStroke::Spec(i, TransformRef::Item(t)),
        });
    }
    if c.mask_reset {
        p.mask_reset = true;
    }
    if c.filter_reset {
        p.filter_reset = true;
    }
    if visit {
        if let Some(i) = c.aliasing {
            p.aliasing = Some(i);
        }
    } else if let Some(i) = c.aliasing.or(c.aliasing_pre_take) {
        p.aliasing = Some(i);
    }
}

/// Latch one state item into `pending` (no context call).
fn latch(p: &mut Pending, i: u32, op: &Op, visit: bool) {
    match op {
        Op::Transform(_) => p.transform = TransformRef::Item(i),
        Op::FillRule(_) => p.fill = Some(i),
        Op::Solid(_) | Op::Paint(_) => p.paint = Some(i),
        Op::PaintTransform(_) | Op::GradientTransform(_) => p.paint_transform = Some(i),
        Op::Stroke(_) => p.stroke = Some(PendingStroke::Fixed(i)),
        Op::StrokeSpec(_) => p.stroke = Some(PendingStroke::Spec(i, p.transform)),
        Op::Blend(_) => p.blend = Some(i),
        Op::Tint(_) => p.tint = Some(i),
        Op::Aliasing(_) => p.aliasing = Some(i),
        Op::ResetMask => p.mask_reset = true,
        Op::ResetFilter => p.filter_reset = true,
        Op::TakeState => p.latch_take(visit),
        _ => {}
    }
}

fn resolve_transform(items: &[Item], t: TransformRef) -> Affine {
    match t {
        TransformRef::Default => Affine::IDENTITY,
        TransformRef::Value(v) => v,
        TransformRef::Item(i) => match &items[i as usize].op {
            Op::Transform(t) => *t,
            _ => Affine::IDENTITY,
        },
    }
}

/// The CPU render state's default stroke (`vello_common`'s `RenderState::default`).
fn default_stroke() -> Stroke {
    Stroke { width: 1.0, join: Join::Bevel, start_cap: Cap::Butt, end_cap: Cap::Butt, ..Stroke::default() }
}

/// Apply to `ctx` whatever `pending` changed since `applied` that `need` asks for, in
/// `replay_scaled`'s space (`off` maps recorded pixels to the target's).
fn flush_replay(items: &[Item], off: Affine, ctx: &mut dyn Canvas, pending: &mut Pending, applied: &mut Applied, need: u16) {
    if pending.take {
        ctx.take_current_state();
        // A take resets the render state only: the aliasing threshold survives it. Its
        // transform is the identity, which is `TransformRef::Default` in recorded space;
        // apply the tile offset so that `applied.transform == Default` stays truthful for
        // tiles away from the origin.
        ctx.set_transform(off);
        let aliasing = applied.aliasing;
        *applied = Applied { aliasing, ..Applied::default() };
        pending.take = false;
    }
    if need & N_TRANSFORM != 0 && (applied.dirty & D_TRANSFORM != 0 || applied.transform != pending.transform) {
        ctx.set_transform(off * resolve_transform(items, pending.transform));
        applied.transform = pending.transform;
        applied.dirty &= !D_TRANSFORM;
    }
    if need & N_FILL != 0 && applied.fill != pending.fill {
        ctx.set_fill_rule(match pending.fill {
            Some(i) => match items[i as usize].op {
                Op::FillRule(f) => f,
                _ => Fill::NonZero,
            },
            None => Fill::NonZero,
        });
        applied.fill = pending.fill;
    }
    if need & N_PAINT != 0 && (applied.dirty & D_PAINT != 0 || applied.paint != pending.paint) {
        ctx.set_paint_dyn(match pending.paint {
            Some(i) => match &items[i as usize].op {
                Op::Solid(c) => PaintType::Solid(*c),
                Op::Paint(p) => (**p).clone(),
                _ => PaintType::Solid(BLACK),
            },
            None => PaintType::Solid(BLACK),
        });
        applied.paint = pending.paint;
        applied.dirty &= !D_PAINT;
    }
    if need & N_PAINT_TRANSFORM != 0 && (applied.dirty & D_PAINT_TRANSFORM != 0 || applied.paint_transform != pending.paint_transform) {
        match pending.paint_transform {
            Some(i) => match &items[i as usize].op {
                Op::PaintTransform(t) => ctx.set_paint_transform(*t),
                Op::GradientTransform(g) => ctx.set_gradient_transform(g.0, g.1),
                _ => {}
            },
            None => ctx.set_paint_transform(Affine::IDENTITY),
        }
        applied.paint_transform = pending.paint_transform;
        applied.dirty &= !D_PAINT_TRANSFORM;
    }
    if need & N_STROKE != 0 && applied.stroke != pending.stroke {
        ctx.set_stroke(match pending.stroke {
            Some(PendingStroke::Fixed(i)) => match &items[i as usize].op {
                Op::Stroke(s) => (**s).clone(),
                _ => default_stroke(),
            },
            Some(PendingStroke::Spec(i, at)) => match &items[i as usize].op {
                Op::StrokeSpec(s) => s.stroke(&(off * resolve_transform(items, at))),
                _ => default_stroke(),
            },
            None => default_stroke(),
        });
        applied.stroke = pending.stroke;
    }
    if need & N_BLEND != 0 && applied.blend != pending.blend {
        ctx.set_blend_mode(match pending.blend {
            Some(i) => match items[i as usize].op {
                Op::Blend(b) => b,
                _ => BlendMode::default(),
            },
            None => BlendMode::default(),
        });
        applied.blend = pending.blend;
    }
    if need & N_TINT != 0 && (applied.dirty & D_TINT != 0 || applied.tint != pending.tint) {
        ctx.set_tint(match pending.tint {
            Some(i) => match items[i as usize].op {
                Op::Tint(t) => t,
                _ => None,
            },
            None => None,
        });
        applied.tint = pending.tint;
        applied.dirty &= !D_TINT;
    }
    if need & N_ALIASING != 0 && applied.aliasing != pending.aliasing {
        ctx.set_aliasing_threshold(match pending.aliasing {
            Some(i) => match items[i as usize].op {
                Op::Aliasing(a) => a,
                _ => None,
            },
            None => None,
        });
        applied.aliasing = pending.aliasing;
    }
    if need & N_MASK_RESET != 0 && pending.mask_reset {
        ctx.reset_mask();
        pending.mask_reset = false;
    }
    if need & N_FILTER_RESET != 0 && pending.filter_reset {
        ctx.reset_filter_effect();
        pending.filter_reset = false;
    }
}

/// `flush_replay` for a `visit` sink, in the list's own pixels.
fn flush_visit(items: &[Item], sink: &mut dyn crate::display::Sink, pending: &mut Pending, applied: &mut Applied, need: u16) {
    if pending.take {
        sink.reset_state();
        *applied = Applied::default();
        pending.take = false;
    }
    // A sink's `reset_state` restores its theme-aware default paint. When the stream's paint is
    // the default but a glyph left another paint behind, reset rather than synthesising solid
    // black; the fields this op needs are reapplied below.
    let default_paint = match pending.paint {
        Some(i) => !matches!(items[i as usize].op, Op::Solid(_) | Op::Paint(_)),
        None => true,
    };
    if need & N_PAINT != 0 && default_paint && (applied.dirty & D_PAINT != 0 || applied.paint != pending.paint) {
        sink.reset_state();
        *applied = Applied::default();
    }
    if need & N_TRANSFORM != 0 && (applied.dirty & D_TRANSFORM != 0 || applied.transform != pending.transform) {
        sink.set_transform(resolve_transform(items, pending.transform));
        applied.transform = pending.transform;
        applied.dirty &= !D_TRANSFORM;
    }
    if need & N_FILL != 0 && applied.fill != pending.fill {
        sink.set_fill_rule(match pending.fill {
            Some(i) => match items[i as usize].op {
                Op::FillRule(f) => f,
                _ => Fill::NonZero,
            },
            None => Fill::NonZero,
        });
        applied.fill = pending.fill;
    }
    if need & N_PAINT != 0 && (applied.dirty & D_PAINT != 0 || applied.paint != pending.paint) {
        if let Some(i) = pending.paint {
            match &items[i as usize].op {
                Op::Solid(c) => sink.set_paint(&PaintType::Solid(*c)),
                Op::Paint(p) => sink.set_paint(p),
                _ => {}
            }
        }
        applied.paint = pending.paint;
        applied.dirty &= !D_PAINT;
    }
    if need & N_PAINT_TRANSFORM != 0 && (applied.dirty & D_PAINT_TRANSFORM != 0 || applied.paint_transform != pending.paint_transform) {
        match pending.paint_transform {
            Some(i) => match &items[i as usize].op {
                Op::PaintTransform(t) => sink.set_paint_transform(*t),
                // Unlike vello_cpu (which adds PIXEL_CENTER_OFFSET = 0.5), vello's GPU
                // fine.wgsl evaluates gradients at integer pixel corners, so keep (-0.5, -0.5).
                Op::GradientTransform(g) => sink.set_paint_transform(g.0 * Affine::translate((-0.5, -0.5)) * g.1),
                _ => {}
            },
            None => sink.set_paint_transform(Affine::IDENTITY),
        }
        applied.paint_transform = pending.paint_transform;
        applied.dirty &= !D_PAINT_TRANSFORM;
    }
    if need & N_STROKE != 0 && applied.stroke != pending.stroke {
        match pending.stroke {
            Some(PendingStroke::Fixed(i)) => {
                if let Op::Stroke(s) = &items[i as usize].op {
                    sink.set_stroke(s);
                }
            }
            Some(PendingStroke::Spec(i, at)) => {
                if let Op::StrokeSpec(s) = &items[i as usize].op {
                    let stroke = s.stroke(&resolve_transform(items, at));
                    sink.set_stroke(&stroke);
                }
            }
            None => sink.set_stroke(&Stroke::default()),
        }
        applied.stroke = pending.stroke;
    }
    if need & N_BLEND != 0 && applied.blend != pending.blend {
        sink.set_blend_mode(match pending.blend {
            Some(i) => match items[i as usize].op {
                Op::Blend(b) => b,
                _ => BlendMode::default(),
            },
            None => BlendMode::default(),
        });
        applied.blend = pending.blend;
    }
    if need & N_TINT != 0 && (applied.dirty & D_TINT != 0 || applied.tint != pending.tint) {
        sink.set_tint(match pending.tint {
            Some(i) => match items[i as usize].op {
                Op::Tint(t) => t,
                _ => None,
            },
            None => None,
        });
        applied.tint = pending.tint;
        applied.dirty &= !D_TINT;
    }
    if need & N_ALIASING != 0 && applied.aliasing != pending.aliasing {
        sink.set_aliasing_threshold(match pending.aliasing {
            Some(i) => match items[i as usize].op {
                Op::Aliasing(a) => a,
                _ => None,
            },
            None => None,
        });
        applied.aliasing = pending.aliasing;
    }
    if need & N_MASK_RESET != 0 {
        pending.mask_reset = false;
    }
    if need & N_FILTER_RESET != 0 {
        pending.filter_reset = false;
    }
}

/// A glyph in a display list: as drawn at the list's scale (`at`), and its unhinted outline and
/// transform there, to draw it at another (where a list serves one, no glyph would be hinted:
/// `DisplayList::serves`).
#[derive(Clone)]
pub(crate) struct GlyphOp {
    pub(crate) at: GlyphAt,
    pub(crate) id: u128,
    pub(crate) outline: Arc<BezPath>,
    pub(crate) transform: Affine,
    pub(crate) color: AlphaColor<Srgb>,
}

/// A glyph as drawn at the list's scale: its cached bitmap placed at a pixel, or (too big to
/// cache) its path and transform.
#[derive(Clone)]
pub(crate) enum GlyphAt {
    Bitmap(Arc<super::glyph_cache::CachedGlyph>, i32, i32),
    Path(Arc<BezPath>, Affine),
}

impl GlyphOp {
    fn replay(&self, ctx: &mut dyn Canvas, doc: u64, off: Affine, target: Rect, ratio: f64) {
        use super::glyph_cache::{draw_placed, draw_rescaled, fill_glyph_path};
        if ratio == 1.0 {
            match &self.at {
                GlyphAt::Bitmap(g, x, y) => draw_placed(ctx, g, *x, *y, self.color, off),
                GlyphAt::Path(p, t) => fill_glyph_path(ctx, p, off * *t, self.color),
            }
        } else {
            let base = Affine::translate((-target.x0, -target.y0));
            draw_rescaled(ctx, doc, self.id, &self.outline, Affine::scale(ratio) * self.transform, self.color, base);
        }
    }

    /// State a glyph's replay reads before drawing: it sets its own paint and transform, so
    /// neither is needed; a bitmap sets its own paint transform, but a path glyph (and any
    /// glyph drawn at another scale) may not.
    fn need(&self, scaled: bool) -> u16 {
        let mut need = N_FILL | N_BLEND | N_ALIASING | N_MASK_RESET | N_FILTER_RESET;
        if self.color == BLACK {
            need |= N_TINT;
        }
        if scaled || !matches!(self.at, GlyphAt::Bitmap(..)) {
            need |= N_PAINT_TRANSFORM;
        }
        need
    }

    /// What it can touch at the list's scale, drawn either way. `outline_box` is
    /// `self.outline.control_box()`, which the recorder computes once per distinct outline.
    fn bbox(&self, outline_box: Rect) -> Rect {
        let at = match &self.at {
            GlyphAt::Bitmap(g, x, y) => g.rect(*x, *y),
            GlyphAt::Path(p, t) => t.transform_rect_bbox(p.bounding_box()),
        };
        // Its unhinted outline's too: hinting and the rounding of its position move it by up to
        // a pixel.
        at.union(self.transform.transform_rect_bbox(outline_box)).inflate(1.0, 1.0)
    }
}

const _: () = assert!(std::mem::size_of::<Item>() <= 96, "display list items stay small");

struct Item {
    op: Op,
    /// Device-space bounds of what the operation can touch (for a push: of its whole group).
    bbox: Rect,
}

const EVERYTHING: Rect = Rect::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY);
const NOTHING: Rect = Rect::new(f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

/// Whether `r` has extent: not empty (`NOTHING`), not degenerate at infinity, and not `NaN`.
/// `EVERYTHING` has extent.
fn has_extent(r: Rect) -> bool {
    r.x0 <= r.x1
        && r.y0 <= r.y1
        && r.x0 < f64::INFINITY
        && r.y0 < f64::INFINITY
        && r.x1 > f64::NEG_INFINITY
        && r.y1 > f64::NEG_INFINITY
}

/// Whether bounds `r` overlap `area`; an empty rectangle (`NOTHING`) touches nothing, even
/// when `area` is `EVERYTHING` (whose infinities `Rect::overlaps` treats as closed).
fn touches(r: Rect, area: Rect) -> bool {
    has_extent(r) && r.overlaps(area)
}

/// A recorded page. `Send + Sync`: workers replay one list concurrently.
pub(crate) struct DisplayList {
    items: Vec<Item>,
    /// Coarse spatial index over `items`, built once in `Recorder::finish`.
    chunks: Vec<Chunk>,
    paths: Vec<BezPath>,
    pub(crate) width: u16,
    pub(crate) height: u16,
    /// Estimated memory: operations, path segments, images (each counted once), and the chunk
    /// index.
    pub(crate) bytes: usize,
    /// Nothing in it was made at its scale's pixels.
    scale_free: bool,
    /// Its smallest glyph that could be hinted, in pixels to the em.
    min_ppem: f64,
}

impl DisplayList {
    /// Whether this list, recorded at `from`, draws the page at `to` as one recorded there would
    /// (up to rounding): nothing in it was made at its scale's pixels, and no glyph is small
    /// enough at `to` to be hinted.
    pub(crate) fn serves(&self, from: f64, to: f64) -> bool {
        to == from || (self.scale_free && to > from && self.min_ppem * (to / from) > super::glyph::MAX_HINTING_PPEM)
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// Draw the part of the list inside `tile` (device pixels of the recorded page) into
    /// `ctx`, whose origin is the tile's top-left.
    pub(crate) fn replay(&self, ctx: &mut dyn Canvas, tile: Rect) {
        self.replay_scaled(ctx, 0, tile, 1.0);
    }

    /// Replay at `ratio` times the recorded scale: `target` is in the target's pixels. Paths and
    /// glyphs are drawn afresh there; images are resampled, so unless the list `serves` the target
    /// scale this is a placeholder until the page is recorded there.
    pub(crate) fn replay_scaled(&self, ctx: &mut dyn Canvas, doc: u64, target: Rect, ratio: f64) {
        let off = Affine::translate((-target.x0, -target.y0)) * Affine::scale(ratio);
        let tile = Rect::new(target.x0 / ratio, target.y0 / ratio, target.x1 / ratio, target.y1 / ratio);
        // Depth of the skipped suffix of the open groups: groups above the executed ones
        // (a skipped push skips everything inside it). State ops latch into `pending`
        // everywhere, skipped or not; `flush_replay` applies them only before a draw or push
        // that hits the tile.
        let mut pending = Pending::default();
        let mut applied = Applied::default();
        let mut skip_depth: i32 = 0;
        let mut i = 0usize;
        while i < self.items.len() {
            let cidx = i / CHUNK;
            let chunk = &self.chunks[cidx];
            let end = ((cidx + 1) * CHUNK).min(self.items.len());
            if !touches(chunk.union, tile) && chunk.min_rel >= -skip_depth {
                apply_chunk(&mut pending, chunk, false);
                skip_depth += chunk.net;
                i = end;
                continue;
            }
            while i < end {
                let it = &self.items[i];
                match &it.op {
                    Op::Transform(_)
                    | Op::FillRule(_)
                    | Op::Solid(_)
                    | Op::Paint(_)
                    | Op::PaintTransform(_)
                    | Op::GradientTransform(_)
                    | Op::Stroke(_)
                    | Op::StrokeSpec(_)
                    | Op::Blend(_)
                    | Op::Tint(_)
                    | Op::Aliasing(_)
                    | Op::ResetMask
                    | Op::ResetFilter
                    | Op::TakeState => latch(&mut pending, i as u32, &it.op, false),
                    Op::Fill(p) => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_DRAW);
                            ctx.fill_path(&self.paths[*p as usize]);
                        }
                    }
                    Op::FillSegment(p, _) if ratio == 1.0 => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_DRAW);
                            ctx.fill_path(&self.paths[*p as usize]);
                        }
                    }
                    // The outline again for the stroke at this scale (or the stroke, if it can't be one).
                    Op::FillSegment(_, ends) => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_ALL);
                            match super::path::segment_outline(*ends, ctx.stroke()) {
                                Some(outline) => ctx.fill_path(&outline),
                                None => ctx.stroke_path(&BezPath::from_vec(vec![PathEl::MoveTo(ends[0]), PathEl::LineTo(ends[1])])),
                            }
                        }
                    }
                    Op::StrokePath(p) => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_STROKE_DRAW);
                            ctx.stroke_path(&self.paths[*p as usize]);
                        }
                    }
                    Op::FillRect(r) => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_DRAW);
                            ctx.fill_rect(r);
                        }
                    }
                    Op::Glyph(g) => {
                        if skip_depth == 0 && touches(it.bbox, tile) {
                            let need = g.need(ratio != 1.0);
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, need);
                            g.replay(ctx, doc, off, target, ratio);
                            // Replaying overwrites the context's transform and paint (and,
                            // for a placed bitmap or a rescaled glyph, paint transform and
                            // tint); mark those applied fields stale without touching the
                            // stream's `pending`.
                            applied.dirty |= D_TRANSFORM | D_PAINT;
                            if ratio != 1.0 || matches!(g.at, GlyphAt::Bitmap(..)) {
                                applied.dirty |= D_PAINT_TRANSFORM | D_TINT;
                            }
                        }
                    }
                    Op::PushClipPath(_) | Op::PushClipRect(_) | Op::PushLayer { .. } => {
                        if skip_depth > 0 {
                            skip_depth += 1;
                        } else if touches(it.bbox, tile) {
                            flush_replay(&self.items, off, ctx, &mut pending, &mut applied, N_GROUP);
                            match &it.op {
                                Op::PushClipPath(p) => ctx.push_clip_path(&self.paths[*p as usize]),
                                Op::PushClipRect(r) => ctx.push_clip_rect(r),
                                Op::PushLayer { clip, blend, opacity, filter } => {
                                    ctx.push_layer(clip.map(|c| &self.paths[c as usize]), *blend, *opacity, None, filter.clone())
                                }
                                _ => unreachable!(),
                            }
                        } else {
                            skip_depth = 1;
                        }
                    }
                    Op::PopClip => {
                        if skip_depth > 0 {
                            skip_depth -= 1;
                        } else {
                            ctx.pop_clip();
                        }
                    }
                    Op::PopLayer => {
                        if skip_depth > 0 {
                            skip_depth -= 1;
                        } else {
                            ctx.pop_layer();
                        }
                    }
                }
                i += 1;
            }
        }
    }
}

impl DisplayList {
    /// Hand the operations that touch `region` to an outside renderer (`crate::display`).
    /// Mirrors `replay` without the tile offset.
    pub(crate) fn visit(&self, sink: &mut dyn crate::display::Sink, region: Option<Rect>) {
        let region = region.unwrap_or(EVERYTHING);
        let mut pending = Pending::default();
        let mut applied = Applied::default();
        let mut skip_depth: i32 = 0;
        let mut i = 0usize;
        while i < self.items.len() {
            let cidx = i / CHUNK;
            let chunk = &self.chunks[cidx];
            let end = ((cidx + 1) * CHUNK).min(self.items.len());
            if !touches(chunk.union, region) && chunk.min_rel >= -skip_depth {
                apply_chunk(&mut pending, chunk, true);
                skip_depth += chunk.net;
                i = end;
                continue;
            }
            while i < end {
                let it = &self.items[i];
                match &it.op {
                    Op::Transform(_)
                    | Op::FillRule(_)
                    | Op::Solid(_)
                    | Op::Paint(_)
                    | Op::PaintTransform(_)
                    | Op::GradientTransform(_)
                    | Op::Stroke(_)
                    | Op::StrokeSpec(_)
                    | Op::Blend(_)
                    | Op::Tint(_)
                    | Op::Aliasing(_)
                    | Op::ResetMask
                    | Op::ResetFilter
                    | Op::TakeState => latch(&mut pending, i as u32, &it.op, true),
                    Op::Fill(p) | Op::FillSegment(p, _) => {
                        if skip_depth == 0 && touches(it.bbox, region) {
                            flush_visit(&self.items, sink, &mut pending, &mut applied, N_DRAW);
                            sink.fill_path(&self.paths[*p as usize]);
                        }
                    }
                    Op::StrokePath(p) => {
                        if skip_depth == 0 && touches(it.bbox, region) {
                            flush_visit(&self.items, sink, &mut pending, &mut applied, N_STROKE_DRAW);
                            sink.stroke_path(&self.paths[*p as usize]);
                        }
                    }
                    Op::FillRect(r) => {
                        if skip_depth == 0 && touches(it.bbox, region) {
                            flush_visit(&self.items, sink, &mut pending, &mut applied, N_DRAW);
                            sink.fill_rect(r);
                        }
                    }
                    // As recorded: a sink draws at the list's scale. The glyph sets its own
                    // transform and paint (and, for a bitmap, an identity paint transform and
                    // its tint), so mark the applied state stale without clobbering `pending`.
                    Op::Glyph(g) => {
                        if skip_depth == 0 && touches(it.bbox, region) {
                            flush_visit(&self.items, sink, &mut pending, &mut applied, g.need(false));
                            match &g.at {
                                GlyphAt::Bitmap(c, x, y) => {
                                    let r = c.rect(*x, *y);
                                    let t = Affine::translate((r.x0, r.y0));
                                    sink.set_transform(t);
                                    sink.set_paint_transform(Affine::IDENTITY);
                                    sink.set_paint(&PaintType::from(c.image()));
                                    let tint = g.color != BLACK;
                                    if tint {
                                        sink.set_tint(Some(Tint { color: g.color, mode: vello_cpu::TintMode::AlphaMask }));
                                    }
                                    sink.fill_rect(&Rect::new(0.0, 0.0, r.width(), r.height()));
                                    if tint {
                                        sink.set_tint(None);
                                    }
                                    applied.transform = TransformRef::Value(t);
                                    applied.dirty |= D_TRANSFORM | D_PAINT | D_PAINT_TRANSFORM | D_TINT;
                                }
                                GlyphAt::Path(p, t) => {
                                    sink.set_paint(&PaintType::Solid(g.color));
                                    sink.set_transform(*t);
                                    sink.fill_path(p);
                                    applied.transform = TransformRef::Value(*t);
                                    applied.dirty |= D_TRANSFORM | D_PAINT;
                                }
                            }
                        }
                    }
                    Op::PushClipPath(_) | Op::PushClipRect(_) | Op::PushLayer { .. } => {
                        if skip_depth > 0 {
                            skip_depth += 1;
                        } else if touches(it.bbox, region) {
                            flush_visit(&self.items, sink, &mut pending, &mut applied, N_GROUP);
                            match &it.op {
                                Op::PushClipPath(p) => sink.push_clip_path(&self.paths[*p as usize]),
                                Op::PushClipRect(r) => sink.push_clip_rect(r),
                                Op::PushLayer { clip, blend, opacity, .. } => sink.push_layer(clip.map(|c| &self.paths[c as usize]), *blend, *opacity),
                                _ => unreachable!(),
                            }
                        } else {
                            skip_depth = 1;
                        }
                    }
                    Op::PopClip => {
                        if skip_depth > 0 {
                            skip_depth -= 1;
                        } else {
                            sink.pop_clip();
                        }
                    }
                    Op::PopLayer => {
                        if skip_depth > 0 {
                            skip_depth -= 1;
                        } else {
                            sink.pop_layer();
                        }
                    }
                }
                i += 1;
            }
        }
    }
}

/// Unwind payload that stops a display-list recording immediately once it exceeds its byte cap
/// or encounters an unrecordable operation, avoiding scanning the rest of the page twice.
pub(crate) struct AbortRecord;

/// Last state ops emitted into `Recorder::items`, so consecutive identical state changes do not
/// each spend a 96-byte `Item`. Both replays latch state ops (inside skipped groups too) into
/// their pending state and apply only what a drawn op needs, so the dedup above stays valid
/// exactly as it was when they applied every op; only `take_current_state` and `record_glyph`
/// invalidate them.
#[derive(Default)]
struct EmittedState {
    transform: Option<[u64; 6]>,
    fill: Option<Fill>,
    blend: Option<BlendMode>,
    paint_transform: Option<[u64; 6]>,
    solid: Option<[u32; 4]>,
    tint_none: bool,
    aliasing: Option<Option<u8>>,
    mask_reset: bool,
    filter_reset: bool,
}

/// A `Canvas` that records. Getters answer from the state it tracks.
pub(crate) struct Recorder {
    items: Vec<Item>,
    paths: Vec<BezPath>,
    /// Open pushes: item index and the union of what was drawn inside.
    open: Vec<(usize, Rect)>,
    /// Per open layer: whether it is a non-isolated backdrop layer (recorded as an
    /// ordinary layer as long as only Normal/SrcOver content draws directly into it).
    layer_backdrop: Vec<bool>,
    width: u16,
    height: u16,
    transform: Affine,
    fill: Fill,
    stroke: Stroke,
    blend: BlendMode,
    emitted: EmittedState,
    settings: RenderSettings,
    /// Fx, not SipHash: probed once per glyph (recording the PDF spec's pages: 4% faster).
    images: FxHashSet<usize>,
    /// With each outline's control box, drawn many times a page (recording SR15's: 3% faster).
    /// Keyed by `Arc` address, which the items keep alive, so it isn't reused while here.
    outlines: FxHashMap<usize, Rect>,
    bytes: usize,
    max_bytes: usize,
    /// Why the page can't be recorded, if it can't.
    pub(crate) unsupported: Option<&'static str>,
    /// Ran past `max_bytes`.
    pub(crate) truncated: bool,
    /// Nothing recorded was made at this scale's pixels (`DisplayList::serves`).
    scale_free: bool,
    /// The smallest glyph that could be hinted, in pixels to the em.
    min_ppem: f64,
    /// Unwind with `AbortRecord` when the page can't be recorded. Off for callers that
    /// don't catch it (the PDF path keeps this on).
    unwind_on_abort: bool,
}

impl Recorder {
    pub(crate) fn new(width: u16, height: u16, max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            paths: Vec::new(),
            open: Vec::new(),
            layer_backdrop: Vec::new(),
            width,
            height,
            transform: Affine::IDENTITY,
            fill: Fill::NonZero,
            stroke: Stroke::default(),
            blend: BlendMode::default(),
            emitted: EmittedState::default(),
            settings: RenderSettings { num_threads: 0, ..RenderSettings::default() },
            images: FxHashSet::default(),
            outlines: FxHashMap::default(),
            bytes: 0,
            max_bytes,
            unsupported: None,
            truncated: false,
            scale_free: true,
            min_ppem: f64::INFINITY,
            unwind_on_abort: true,
        }
    }

    pub(crate) fn new_no_unwind(width: u16, height: u16, max_bytes: usize) -> Self {
        Self { unwind_on_abort: false, ..Self::new(width, height, max_bytes) }
    }

    pub(crate) fn finish(mut self) -> Option<DisplayList> {
        if self.unsupported.is_some() || self.truncated || !self.open.is_empty() {
            return None;
        }
        self.items.shrink_to_fit();
        self.paths.shrink_to_fit();
        // One chunk per 512 items: a few dozen bytes against the items' 96 each, built in the
        // same single pass as the shrink above.
        let chunks = build_chunks(&self.items);
        let bytes = self.bytes.saturating_add(chunks.len().saturating_mul(std::mem::size_of::<Chunk>()));
        Some(DisplayList {
            items: self.items,
            chunks,
            paths: self.paths,
            width: self.width,
            height: self.height,
            bytes,
            scale_free: self.scale_free,
            min_ppem: self.min_ppem,
        })
    }

    fn live(&self) -> bool {
        self.unsupported.is_none() && !self.truncated
    }

    fn give_up(&mut self) {
        self.items = Vec::new();
        self.paths = Vec::new();
        self.open = Vec::new();
        self.layer_backdrop = Vec::new();
        self.images = FxHashSet::default();
        self.outlines = FxHashMap::default();
        self.bytes = 0;
        // Targets built with `panic = "abort"` (such as wasm32-unknown-unknown) trap on
        // `resume_unwind`; callers without a catch on this path also just let `live()`
        // ignore the rest of the page.
        if self.unwind_on_abort {
            #[cfg(panic = "unwind")]
            std::panic::resume_unwind(Box::new(AbortRecord));
        }
    }

    fn account(&mut self, bytes: usize) {
        if !self.live() {
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            self.truncated = true;
            self.give_up();
        }
    }

    fn push_item(&mut self, op: Op, bbox: Rect) {
        self.account(std::mem::size_of::<Item>());
        if !self.live() {
            return;
        }
        self.items.push(Item { op, bbox });
    }

    fn add_path(&mut self, p: &BezPath) -> u32 {
        self.account(p.elements().len() * std::mem::size_of::<PathEl>() + 32);
        if !self.live() {
            return 0;
        }
        self.paths.push(p.clone());
        (self.paths.len() - 1) as u32
    }

    fn state(&mut self, op: Op) {
        if self.live() {
            self.push_item(op, EVERYTHING);
        }
    }

    fn draw(&mut self, op: Op, bbox: Rect) {
        if !self.live() {
            return;
        }
        if self.blend != BlendMode::default() && self.layer_backdrop.last() == Some(&true) {
            self.unsupported("non-isolated transparency group");
            return;
        }
        let bbox = if bbox.is_finite() { bbox } else { EVERYTHING };
        if let Some((_, u)) = self.open.last_mut() {
            *u = u.union(bbox);
        }
        self.push_item(op, bbox);
    }

    fn device_bbox(&self, r: Rect) -> Rect {
        self.transform.transform_rect_bbox(r)
    }

    fn stroke_bbox(&self, r: Rect) -> Rect {
        let [a, b, c, d, ..] = self.transform.as_coeffs();
        let s = (a * d - b * c).abs().sqrt();
        let w = self.stroke.width * s * 0.5 * self.stroke.miter_limit.max(1.0) + 2.0;
        self.device_bbox(r).inflate(w, w)
    }

    fn push_group(&mut self, op: Op, clip: Option<Rect>) {
        let i = self.items.len();
        self.push_item(op, clip.unwrap_or(EVERYTHING));
        if self.live() {
            self.open.push((i, NOTHING));
        }
    }

    fn pop_group(&mut self, op: Op) {
        let Some((i, drawn)) = self.open.pop() else {
            self.unsupported("unbalanced group");
            return;
        };
        self.push_item(op, EVERYTHING);
        if !self.live() {
            return;
        }
        // A group shows at most what it drew, inside its clip. An empty group (nothing drawn)
        // stays `NOTHING`: intersecting `NOTHING` with a clip would otherwise clamp to a
        // degenerate rectangle at +infinity that widens its parent and chunk bounds.
        let item = &mut self.items[i];
        let shown = if has_extent(drawn) && has_extent(item.bbox) {
            item.bbox.intersect(drawn)
        } else {
            NOTHING
        };
        item.bbox = if has_extent(shown) { shown } else { NOTHING };
        if has_extent(shown) && let Some((_, u)) = self.open.last_mut() {
            *u = u.union(shown);
        }
    }
}

impl Canvas for Recorder {
    fn width(&self) -> u16 {
        self.width
    }
    fn height(&self) -> u16 {
        self.height
    }
    fn set_transform(&mut self, t: Affine) {
        self.transform = t;
        let bits = t.as_coeffs().map(f64::to_bits);
        if self.emitted.transform == Some(bits) {
            return;
        }
        self.emitted.transform = Some(bits);
        self.state(Op::Transform(t));
    }
    fn transform(&self) -> &Affine {
        &self.transform
    }
    fn set_fill_rule(&mut self, f: Fill) {
        self.fill = f;
        if self.emitted.fill == Some(f) {
            return;
        }
        self.emitted.fill = Some(f);
        self.state(Op::FillRule(f));
    }
    fn fill_rule(&self) -> &Fill {
        &self.fill
    }
    fn set_paint_dyn(&mut self, p: PaintType) {
        if let PaintType::Solid(c) = p {
            let bits = c.components.map(f32::to_bits);
            if self.emitted.solid == Some(bits) {
                return;
            }
            self.emitted.solid = Some(bits);
            self.state(Op::Solid(c));
            return;
        }
        self.emitted.solid = None;
        if let PaintType::Image(img) = &p
            && let ImageSource::Pixmap(px) = &img.image
            && self.images.insert(std::sync::Arc::as_ptr(px) as usize)
        {
            self.account(px.width() as usize * px.height() as usize * 4);
        }
        self.account(std::mem::size_of::<PaintType>());
        self.state(Op::Paint(Box::new(p)));
    }
    fn set_paint_transform(&mut self, t: Affine) {
        let bits = t.as_coeffs().map(f64::to_bits);
        if self.emitted.paint_transform == Some(bits) {
            return;
        }
        self.emitted.paint_transform = Some(bits);
        self.state(Op::PaintTransform(t));
    }
    fn set_gradient_transform(&mut self, inverse: Affine, gradient: Affine) {
        self.emitted.paint_transform = None;
        self.account(std::mem::size_of::<(Affine, Affine)>());
        self.state(Op::GradientTransform(Box::new((inverse, gradient))));
    }
    fn set_stroke_spec(&mut self, s: &super::path::StrokeSpec) {
        self.stroke = s.stroke(&self.transform);
        self.account(std::mem::size_of::<super::path::StrokeSpec>());
        self.state(Op::StrokeSpec(Box::new(s.clone())));
    }
    fn set_stroke(&mut self, s: Stroke) {
        self.stroke = s.clone();
        self.account(std::mem::size_of::<Stroke>());
        self.state(Op::Stroke(Box::new(s)));
    }
    fn stroke(&self) -> &Stroke {
        &self.stroke
    }
    fn set_blend_mode(&mut self, b: BlendMode) {
        self.blend = b;
        if self.emitted.blend == Some(b) {
            return;
        }
        self.emitted.blend = Some(b);
        self.state(Op::Blend(b));
    }
    fn blend_mode(&self) -> BlendMode {
        self.blend
    }
    fn set_tint(&mut self, t: Option<Tint>) {
        if t.is_none() && self.emitted.tint_none {
            return;
        }
        self.emitted.tint_none = t.is_none();
        self.state(Op::Tint(t));
    }
    fn set_aliasing_threshold(&mut self, a: Option<u8>) {
        if self.emitted.aliasing == Some(a) {
            return;
        }
        self.emitted.aliasing = Some(a);
        self.state(Op::Aliasing(a));
    }
    fn fill_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(p.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(p);
            self.draw(Op::Fill(i), bbox);
        }
    }
    fn fill_segment(&mut self, ends: [Point; 2], outline: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(outline.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(outline);
            self.draw(Op::FillSegment(i, ends), bbox);
        }
    }
    fn stroke_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.stroke_bbox(p.bounding_box());
            let i = self.add_path(p);
            self.draw(Op::StrokePath(i), bbox);
        }
    }
    fn fill_rect(&mut self, r: &Rect) {
        if self.live() {
            let bbox = self.device_bbox(*r).inflate(1.0, 1.0);
            self.draw(Op::FillRect(*r), bbox);
        }
    }
    fn push_clip_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(p.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(p);
            self.push_group(Op::PushClipPath(i), Some(bbox));
        }
    }
    fn push_clip_rect(&mut self, r: &Rect) {
        if self.live() {
            let bbox = self.device_bbox(*r).inflate(1.0, 1.0);
            self.push_group(Op::PushClipRect(*r), Some(bbox));
        }
    }
    fn pop_clip(&mut self) {
        if self.live() {
            self.pop_group(Op::PopClip);
        }
    }
    fn push_layer(&mut self, clip: Option<&BezPath>, blend: Option<BlendMode>, opacity: Option<f32>, mask: Option<Mask>, filter: Option<Filter>) {
        if mask.is_some() {
            self.unsupported("mask layer");
        }
        if filter.is_some() {
            self.unsupported("filter layer");
        }
        if blend.is_some_and(|b| b != BlendMode::default()) && self.layer_backdrop.last() == Some(&true) {
            self.unsupported("non-isolated transparency group");
        }
        if self.live() {
            let bbox = clip.map(|c| self.device_bbox(c.bounding_box()).inflate(1.0, 1.0));
            let clip = clip.map(|c| self.add_path(c));
            self.push_group(Op::PushLayer { clip, blend, opacity, filter }, bbox);
            self.layer_backdrop.push(false);
        }
    }
    fn push_backdrop_layer(&mut self, opacity: Option<f32>, mask: Option<Mask>) {
        // With Normal-only content, SrcOver associativity makes a non-isolated
        // Normal-blend group identical to an isolated layer; fall back only if a
        // non-Normal blend (or soft mask) is actually used inside it.
        if mask.is_some() {
            self.unsupported("mask layer");
        }
        if self.live() {
            self.push_group(Op::PushLayer { clip: None, blend: Some(BlendMode::default()), opacity, filter: None }, None);
            self.layer_backdrop.push(true);
        }
    }
    fn pop_layer(&mut self) {
        if self.live() {
            self.layer_backdrop.pop();
            self.pop_group(Op::PopLayer);
        }
    }
    fn set_mask(&mut self, _m: Mask) {
        self.unsupported("soft mask");
    }
    fn reset_mask(&mut self) {
        if self.emitted.mask_reset {
            return;
        }
        self.emitted.mask_reset = true;
        self.state(Op::ResetMask);
    }
    fn reset_filter_effect(&mut self) {
        if self.emitted.filter_reset {
            return;
        }
        self.emitted.filter_reset = true;
        self.state(Op::ResetFilter);
    }
    fn take_current_state(&mut self) {
        self.emitted = EmittedState::default();
        self.state(Op::TakeState);
    }
    fn render_settings(&self) -> &RenderSettings {
        &self.settings
    }
    fn flush(&mut self) {}
    fn render_to(&mut self, _pix: &mut Pixmap, _res: &mut Resources) {}
    fn recording(&self) -> bool {
        true
    }
    fn unsupported(&mut self, what: &'static str) {
        if self.unsupported.is_none() {
            self.unsupported = Some(what);
            self.give_up();
        }
    }
    fn scale_bound(&mut self) {
        self.scale_free = false;
    }
    fn can_fit(&self, bytes: usize) -> bool {
        self.live() && self.bytes.saturating_add(bytes) <= self.max_bytes
    }
    fn cannot_hold(&mut self, bytes: usize) -> bool {
        if self.live() && self.bytes.saturating_add(bytes) > self.max_bytes {
            self.truncated = true;
            self.give_up();
        }
        !self.live()
    }
    fn record_glyph(&mut self, g: GlyphOp, ppem: Option<f64>) {
        if let Some(p) = ppem {
            self.min_ppem = self.min_ppem.min(p);
        }
        if !self.live() {
            return;
        }
        // Replaying a glyph mutates the target canvas's transform, paint, paint transform and
        // tint when it hits a tile, so subsequent state ops must be emitted. It doesn't change
        // the fill rule.
        self.emitted.transform = None;
        self.emitted.paint_transform = None;
        self.emitted.solid = None;
        self.emitted.tint_none = false;
        if let GlyphAt::Bitmap(c, ..) = &g.at
            && self.images.insert(Arc::as_ptr(c.pixmap()) as usize)
        {
            self.account(c.bytes());
        }
        let n = self.outlines.len();
        let outline_box = *self.outlines.entry(Arc::as_ptr(&g.outline) as usize).or_insert_with(|| g.outline.control_box());
        if self.outlines.len() > n {
            self.account(g.outline.elements().len() * std::mem::size_of::<PathEl>() + 32);
        }
        self.account(std::mem::size_of::<GlyphOp>());
        let bbox = g.bbox(outline_box);
        self.draw(Op::Glyph(Box::new(g)), bbox);
    }
}
