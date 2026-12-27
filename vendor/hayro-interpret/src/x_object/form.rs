use super::xobject_oc;
use crate::CacheKey;
use crate::cache::Cache;
use crate::context::Context;
use crate::device::Device;
use crate::util::hash128;
use crate::{ClipPath, FillRule, interpret};
use hayro_syntax::content::TypedIter;
use hayro_syntax::content::ops::TypedInstruction;
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Dict, ObjectIdentifier, Stream};
use hayro_syntax::page::Resources;
use kurbo::{Affine, Rect, Shape};
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

/// A form's content stream: the file's bytes, or decoded once and shared by its placements.
pub(crate) enum FormContent<'a> {
    Decoded(Cow<'a, [u8]>),
    Shared(Arc<[u8]>),
}

impl AsRef<[u8]> for FormContent<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Decoded(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }
}

/// Bytes the form contents of a document keep at most (`FormContents`).
const FORM_CONTENT_BYTES: usize = 32 << 20;
/// What a form kept costs besides its bytes: its entry and allocation.
const FORM_ENTRY_BYTES: usize = 128;
/// Maximum cached resolved form headers and indirect `/BBox` arrays per document.
const MAX_FORM_META_ENTRIES: usize = 4096;

/// Resolved fixed metadata of a Form XObject (excluding its borrowed `Dict` and `Resources`).
#[derive(Clone, Copy)]
struct FormMeta {
    matrix: Affine,
    bbox: [f32; 4],
    is_transparency_group: bool,
    isolated: bool,
    knockout: bool,
}

/// Patched: the decoded content and resolved header metadata of the document's forms, the least
/// recently drawn dropped past `FORM_CONTENT_BYTES` / `MAX_FORM_META_ENTRIES`. A form is decoded
/// and its `/BBox` (including oversized or invalid indirect arrays) re-parsed at every placement
/// otherwise.
#[derive(Default)]
struct FormContents {
    /// By stream: the bytes, the decode limit they were decoded within, and when last used.
    forms: FxHashMap<u128, (Arc<[u8]>, usize, u64)>,
    /// By indirect form stream: resolved metadata, or `Err(limit)` when resolution failed under
    /// a stream decode limit of `limit` (so a later, larger limit can retry an object stream).
    meta: FxHashMap<u128, (Result<FormMeta, usize>, u64)>,
    /// By indirect `/BBox` object identifier: resolved rectangle, or `Err(limit)` when invalid,
    /// so distinct forms sharing one large indirect `/BBox` parse it once.
    bboxes: FxHashMap<ObjectIdentifier, (Result<[f32; 4], usize>, u64)>,
    bytes: usize,
    clock: u64,
}

fn evict_lru<K: Copy + Eq + std::hash::Hash, V>(map: &mut FxHashMap<K, (V, u64)>, max: usize) {
    if map.len() <= max {
        return;
    }
    let target = max / 4 * 3;
    let mut by_use: Vec<(u64, K)> = map.iter().map(|(k, (_, used))| (*used, *k)).collect();
    by_use.sort_unstable_by_key(|&(used, _)| used);
    for (_, k) in by_use {
        if map.len() <= target {
            break;
        }
        map.remove(&k);
    }
}

impl FormContents {
    /// The bytes kept for `key`, if they were decoded within `limit`: a decode within it now
    /// gives the same bytes (one past it, even in a filter's intermediate stage, fails).
    fn get(&mut self, key: u128, limit: usize) -> Option<Arc<[u8]>> {
        self.clock += 1;
        let (bytes, within, used) = self.forms.get_mut(&key)?;
        if *within > limit {
            return None;
        }
        *used = self.clock;
        Some(bytes.clone())
    }

    fn insert(&mut self, key: u128, bytes: Arc<[u8]>, limit: usize) {
        let cost = bytes.len() + FORM_ENTRY_BYTES;
        // One form past a quarter of the store would push out most of the others.
        if cost > FORM_CONTENT_BYTES / 4 {
            return;
        }
        self.clock += 1;
        if let Some((old, ..)) = self.forms.insert(key, (bytes, limit, self.clock)) {
            self.bytes -= old.len() + FORM_ENTRY_BYTES;
        }
        self.bytes += cost;
        if self.bytes > FORM_CONTENT_BYTES {
            // Down to three quarters at once, so a sweep is paid for by many insertions.
            let mut by_use: Vec<(u64, u128)> = self.forms.iter().map(|(k, (.., used))| (*used, *k)).collect();
            by_use.sort_unstable();
            for (_, k) in by_use {
                if self.bytes <= FORM_CONTENT_BYTES / 4 * 3 {
                    break;
                }
                if let Some((bytes, ..)) = self.forms.remove(&k) {
                    self.bytes -= bytes.len() + FORM_ENTRY_BYTES;
                }
            }
            self.forms.shrink_to_fit();
        }
    }
}

fn form_store(cache: &Cache) -> Option<Arc<Mutex<FormContents>>> {
    const FORMS: u128 = 0x6861_7972_6f2d_666f_726d_2d63_6f6e_7465;
    cache.get_or_insert_with(FORMS, || Some(Arc::new(Mutex::new(FormContents::default()))))
}

fn read_form_meta(dict: &Dict<'_>, store: Option<&Mutex<FormContents>>) -> Option<FormMeta> {
    let bbox = if let (Some(store), Some(bbox_ref)) = (store, dict.get_ref(BBOX)) {
        let id: ObjectIdentifier = bbox_ref.into();
        let limit = hayro_syntax::max_decoded_len();
        let cached = {
            let mut locked = store.lock().unwrap();
            locked.clock += 1;
            let now = locked.clock;
            locked.bboxes.get_mut(&id).and_then(|(val, used)| match *val {
                Ok(v) => {
                    *used = now;
                    Some(Some(v))
                }
                Err(failed_limit) if failed_limit >= limit => {
                    *used = now;
                    Some(None)
                }
                Err(_) => None,
            })
        };
        match cached {
            Some(val) => val?,
            None => {
                let val = dict.get::<[f32; 4]>(BBOX);
                let mut locked = store.lock().unwrap();
                locked.clock += 1;
                let now = locked.clock;
                locked.bboxes.insert(id, (val.ok_or(limit), now));
                evict_lru(&mut locked.bboxes, MAX_FORM_META_ENTRIES);
                val?
            }
        }
    } else {
        dict.get::<[f32; 4]>(BBOX)?
    };

    let matrix = Affine::new(
        dict.get::<[f64; 6]>(MATRIX)
            .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
    );
    let group = dict.get::<Dict<'_>>(GROUP);
    let is_transparency_group = group.is_some();
    let flag = |key| {
        group
            .as_ref()
            .and_then(|g| g.get::<bool>(key))
            .unwrap_or(false)
    };
    let (isolated, knockout) = (flag(I), flag(K));

    Some(FormMeta {
        matrix,
        bbox,
        is_transparency_group,
        isolated,
        knockout,
    })
}

/// The resolved metadata of `stream`, kept in `store` (including `None` for invalid `/BBox`) so
/// repeated placements of the same form do not re-parse indirect `/BBox`, `/Matrix` or `/Group`.
fn cached_meta(stream: &Stream<'_>, store: &Mutex<FormContents>, key: u128) -> Option<FormMeta> {
    let limit = hayro_syntax::max_decoded_len();
    {
        let mut locked = store.lock().unwrap();
        locked.clock += 1;
        let now = locked.clock;
        if let Some((meta, used)) = locked.meta.get_mut(&key) {
            match *meta {
                Ok(m) => {
                    *used = now;
                    return Some(m);
                }
                Err(failed_limit) if failed_limit >= limit => {
                    *used = now;
                    return None;
                }
                Err(_) => {}
            }
        }
    }
    let meta = read_form_meta(stream.dict(), Some(store));
    let mut locked = store.lock().unwrap();
    locked.clock += 1;
    let now = locked.clock;
    locked.meta.insert(key, (meta.ok_or(limit), now));
    evict_lru(&mut locked.meta, MAX_FORM_META_ENTRIES);
    meta
}

/// The decoded content of `stream`, kept in `store` for the document's other placements of it.
fn decoded_content<'a>(
    stream: &Stream<'a>,
    store: &Mutex<FormContents>,
    key: u128,
) -> Option<FormContent<'a>> {
    let limit = hayro_syntax::max_decoded_len();
    if let Some(bytes) = store.lock().unwrap().get(key, limit) {
        return Some(FormContent::Shared(bytes));
    }
    match stream.decoded_data().ok()? {
        // Unfiltered: the file's own bytes, nothing to keep.
        Cow::Borrowed(bytes) => Some(FormContent::Decoded(Cow::Borrowed(bytes))),
        Cow::Owned(bytes) => {
            let bytes: Arc<[u8]> = bytes.into();
            store.lock().unwrap().insert(key, bytes.clone(), limit);
            Some(FormContent::Shared(bytes))
        }
    }
}

pub(crate) struct FormXObject<'a> {
    pub(crate) decoded: FormContent<'a>,
    pub(crate) matrix: Affine,
    pub(crate) bbox: [f32; 4],
    is_transparency_group: bool,
    isolated: bool,
    knockout: bool,
    pub(crate) dict: Dict<'a>,
    pub(crate) resources: Option<Resources<'a>>,
}

impl<'a> FormXObject<'a> {
    pub(crate) fn new(stream: &Stream<'a>) -> Option<Self> {
        let meta = read_form_meta(stream.dict(), None)?;
        let decoded = FormContent::Decoded(stream.decoded_data().ok()?);
        Some(Self::from_parts(stream, meta, decoded))
    }

    /// Patched: as `new`, the header metadata and content resolved once for the document's
    /// placements of it (and invalid `/BBox` rejected before decoding the stream).
    pub(crate) fn new_in(stream: &Stream<'a>, cache: &Cache) -> Option<Self> {
        let store = form_store(cache)?;
        if stream.dict().obj_id().is_none() {
            let meta = read_form_meta(stream.dict(), Some(&store))?;
            let decoded = FormContent::Decoded(stream.decoded_data().ok()?);
            return Some(Self::from_parts(stream, meta, decoded));
        }
        let key = stream.cache_key();
        let meta = cached_meta(stream, &store, key)?;
        let decoded = decoded_content(stream, &store, key)?;
        Some(Self::from_parts(stream, meta, decoded))
    }

    fn from_parts(stream: &Stream<'a>, meta: FormMeta, decoded: FormContent<'a>) -> Self {
        let dict = stream.dict();
        let resources = dict.get(RESOURCES).map(Resources::new);

        Self {
            decoded,
            matrix: meta.matrix,
            is_transparency_group: meta.is_transparency_group,
            isolated: meta.isolated,
            knockout: meta.knockout,
            bbox: meta.bbox,
            dict: dict.clone(),
            resources,
        }
    }

    /// Patched: resolve a form's metadata and cull hidden or off-screen placements by `/BBox`
    /// (ISO 32000-1 8.10.1) before decompressing its content stream.
    pub(crate) fn draw_from_stream(
        stream: &Stream<'a>,
        resources: &Resources<'a>,
        context: &mut Context<'a>,
        device: &mut impl Device<'a>,
    ) {
        if !context.ocg_state.is_visible() {
            return;
        }
        let cache = context.interpreter_cache.object_cache.clone();
        let Some(store) = form_store(&cache) else {
            return;
        };
        let indirect_key = stream.dict().obj_id().map(|_| stream.cache_key());
        let Some(meta) = (match indirect_key {
            Some(key) => cached_meta(stream, &store, key),
            None => read_form_meta(stream.dict(), Some(&store)),
        }) else {
            return;
        };
        if !context.begin_nested_interpretation() {
            return;
        }
        let ocg_scope = context.ocg_state.push_scope();
        let has_oc = xobject_oc(stream.dict(), context);
        if has_oc && !context.ocg_state.is_visible() {
            context.ocg_state.pop_scope(ocg_scope);
            context.end_nested_interpretation();
            return;
        }
        if Self::is_offscreen(meta.matrix, meta.bbox, context, device) {
            context.path_mut().truncate(0);
            context.ocg_state.pop_scope(ocg_scope);
            context.end_nested_interpretation();
            return;
        }
        let decoded = match indirect_key {
            Some(key) => decoded_content(stream, &store, key),
            None => stream.decoded_data().ok().map(FormContent::Decoded),
        };
        if let Some(decoded) = decoded {
            let form = Self::from_parts(stream, meta, decoded);
            form.draw_visible(resources, context, device);
        }
        context.ocg_state.pop_scope(ocg_scope);
        context.end_nested_interpretation();
    }

    fn is_offscreen(
        matrix: Affine,
        bbox: [f32; 4],
        context: &Context<'a>,
        device: &mut impl Device<'a>,
    ) -> bool {
        let [x0, y0, x1, y1] = bbox.map(f64::from);
        let bounds = Rect::new(x0, y0, x1, y1).abs();
        let device_bbox = (context.ctm() * matrix).transform_rect_bbox(bounds);
        device_bbox.is_finite() && device.skip_offscreen(device_bbox.inflate(1.0, 1.0))
    }

    pub(crate) fn draw(
        &self,
        resources: &Resources<'a>,
        context: &mut Context<'a>,
        device: &mut impl Device<'a>,
    ) {
        if !context.ocg_state.is_visible() {
            return;
        }

        if !context.begin_nested_interpretation() {
            return;
        }

        // The form's own `/OC` frame and anything its stream leaves open end with it, so a
        // stray `EMC` can't pop the caller's frame.
        let ocg_scope = context.ocg_state.push_scope();

        let has_oc = xobject_oc(&self.dict, context);
        if has_oc && !context.ocg_state.is_visible() {
            context.ocg_state.pop_scope(ocg_scope);
            context.end_nested_interpretation();
            return;
        }

        if Self::is_offscreen(self.matrix, self.bbox, context, device) {
            context.path_mut().truncate(0);
            context.ocg_state.pop_scope(ocg_scope);
            context.end_nested_interpretation();
            return;
        }

        self.draw_visible(resources, context, device);

        context.ocg_state.pop_scope(ocg_scope);
        context.end_nested_interpretation();
    }

    fn draw_visible(
        &self,
        resources: &Resources<'a>,
        context: &mut Context<'a>,
        device: &mut impl Device<'a>,
    ) {
        // A group in a knockout group is one element: its shape clears the group first.
        if self.is_transparency_group && device.knocks_out() {
            let shape_scope = context.ocg_state.push_scope();
            device.push_knockout_shape();
            self.draw_content(resources, context, device);
            device.pop_knockout_shape();
            context.ocg_state.pop_scope(shape_scope);
        }
        self.draw_content(resources, context, device);
    }

    fn draw_content(
        &self,
        resources: &Resources<'a>,
        context: &mut Context<'a>,
        device: &mut impl Device<'a>,
    ) {
        let iter = TypedIter::new(self.decoded.as_ref());

        context.path_mut().truncate(0);
        context.save_state();
        context.pre_concat_affine(self.matrix);
        context.push_root_transform();

        let [x0, y0, x1, y1] = self.bbox.map(f64::from);
        let bounds = Rect::new(x0, y0, x1, y1);
        if self.is_transparency_group {
            let mask = context
                .compositing_mut()
                .soft_mask
                .take()
                .map(|m| m.for_group(context.ctm().transform_rect_bbox(bounds)));
            device.push_group(
                context.fill_paint().alpha,
                mask,
                std::mem::take(&mut context.compositing_mut().blend_mode),
                self.isolated,
                self.knockout,
            );

            context.fill_paint_mut().alpha = 1.0;
            context.stroke_paint_mut().alpha = 1.0;
        }

        let handled = self.isolated
            && !self.knockout
            && self.dict.obj_id().is_some()
            && self.resources.as_ref().is_some_and(|resources| {
                device.draw_isolated(&IsolatedForm {
                    form: self,
                    context,
                    resources,
                    bounds,
                    transform: context.ctm(),
                })
            });
        if !handled {
            device.push_clip_path(&ClipPath {
                path: context.ctm() * bounds.to_path(0.1),
                fill: FillRule::NonZero,
            });
            interpret(
                iter,
                self.resources.as_ref().unwrap_or(resources),
                context,
                device,
            );
            device.pop_clip();
        }

        if self.is_transparency_group {
            device.pop_transparency_group();
        }

        context.pop_root_transform();
        context.restore_state(device);
    }
}

/// An indirect, self-contained transparency group after its external opacity,
/// blend and soft mask have been taken by the caller's transparency layer.
pub struct IsolatedForm<'b, 'a> {
    form: &'b FormXObject<'a>,
    resources: &'b Resources<'a>,
    context: &'b Context<'a>,
    /// The form-space clip.
    pub bounds: Rect,
    /// Form space to the enclosing device.
    pub transform: Affine,
}

impl<'a> IsolatedForm<'_, 'a> {
    /// Identity of the source and inherited state, excluding the raster transform.
    /// Reject state that cannot be compared without keeping interpreter objects alive.
    pub fn source_key(&self) -> Option<u128> {
        let ctx = self.context;
        let text = ctx.text_state();
        if text.font.is_some()
            || text.font_dict.is_some()
            || text.clip_shown
            || !text.clip_paths.is_empty()
            || ctx.compositing().transfer_function.is_some()
        {
            return None;
        }
        let mut colors = Vec::new();
        for paint in [ctx.fill_paint(), ctx.stroke_paint()] {
            if paint.pattern.is_some() {
                return None;
            }
            colors.push((
                paint.color_space.device_kind()?,
                paint.color.iter().map(|c| c.to_bits()).collect::<Vec<_>>(),
            ));
        }
        let stroke = ctx.stroke_props();
        Some(hash128(&(
            self.form.dict.obj_id()?,
            ctx.nesting_depth(),
            ctx.settings
                .ocg_visibility
                .as_ref()
                .map(|v| v.fingerprint()),
            colors,
            (
                stroke.line_width.to_bits(),
                stroke.line_cap as u8,
                stroke.line_join as u8,
                stroke.miter_limit.to_bits(),
                stroke.dash_offset.to_bits(),
                stroke
                    .dash_array
                    .iter()
                    .map(|c| c.to_bits())
                    .collect::<Vec<_>>(),
            ),
            (
                text.char_space.to_bits(),
                text.word_space.to_bits(),
                text.horizontal_scaling.to_bits(),
                text.leading.to_bits(),
                text.font_size.to_bits(),
                text.rise.to_bits(),
                text.render_mode as u8,
                text.text_matrix.cache_key(),
                text.text_line_matrix.cache_key(),
            ),
        )))
    }

    /// Evaluate the group on an independent transparent surface. The caller supplies
    /// the form-space clip when compositing, so antialiased edges aren't clipped twice.
    pub fn interpret(&self, device: &mut impl Device<'a>, transform: Affine, target: Rect) {
        let mut state = self.context.snapshot();
        state.ctm = transform;
        let mut ctx = Context::new_with(
            transform,
            target,
            &self.context.interpreter_cache,
            self.context.xref,
            self.context.settings.clone(),
            state,
            self.context.nesting_depth(),
        );
        interpret(
            TypedIter::new(self.form.decoded.as_ref()),
            self.resources,
            &mut ctx,
            device,
        );
    }

    /// Estimate calls and path work without expanding the form DAG. Only follow
    /// indirect forms with their own resources. This is a planning hint, never
    /// a replacement for charging actual draws (including cache hits).
    pub fn exceeds_work(&self, calls: u64, segments: u64, mut check: impl FnMut()) -> bool {
        type Work = (u64, u64);
        fn count(
            form: &FormXObject<'_>,
            depth: u32,
            limit: Work,
            seen: &mut FxHashMap<u128, Work>,
            check: &mut impl FnMut(),
            cache: &Cache,
        ) -> Work {
            let Some(resources) = &form.resources else {
                return (1, 0);
            };
            if depth >= crate::context::MAX_NESTED_INTERPRETATION_DEPTH {
                return (0, 0);
            }
            let mut iter = TypedIter::new(form.decoded.as_ref());
            let mut work: Work = (1, 0);
            while let Some(op) = iter.next() {
                use TypedInstruction::*;
                check();
                match op {
                    RectPath(_) => work.1 += 5,
                    MoveTo(_) | LineTo(_) | CubicTo(_) | CubicStartTo(_) | CubicEndTo(_)
                    | ClosePath(_) => work.1 += 1,
                    XObject(x) => {
                        let Some(stream) = resources.get_x_object(x.0) else {
                            continue;
                        };
                        let dict = stream.dict();
                        if dict.obj_id().is_none()
                            || !dict
                                .get::<hayro_syntax::object::Name<'_>>(SUBTYPE)
                                .is_some_and(|name| name.as_ref() == FORM)
                        {
                            continue;
                        }
                        let key = stream.cache_key();
                        let child = if let Some(&n) = seen.get(&key) {
                            n
                        } else {
                            // A back edge must not decode the entire active chain again.
                            seen.insert(key, (0, 0));
                            let n = FormXObject::new_in(&stream, cache)
                                .map_or((0, 0), |f| count(&f, depth + 1, limit, seen, check, cache));
                            seen.insert(key, n);
                            n
                        };
                        work.0 = work.0.saturating_add(child.0);
                        work.1 = work.1.saturating_add(child.1);
                    }
                    _ => {}
                }
                if work.0 > limit.0 || work.1 > limit.1 {
                    break;
                }
            }
            work
        }
        let mut seen = FxHashMap::default();
        if let Some(id) = self.form.dict.obj_id() {
            seen.insert(hash128(&id), (0, 0));
        }
        let work = count(
            self.form,
            self.context.nesting_depth(),
            (calls, segments),
            &mut seen,
            &mut check,
            &self.context.interpreter_cache.object_cache,
        );
        work.0 > calls || work.1 > segments
    }
}
