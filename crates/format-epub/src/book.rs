//! EPUB publication handle, chapter cache, and immutable paginated layout snapshot.

use std::collections::VecDeque;
use std::hash::Hash;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rustc_hash::FxHashMap;

use crate::budget::{CancelFn, Limits};
use crate::container::Container;
use crate::drm::{self, EncryptionInfo};
use crate::error::{Error, Result};
use crate::fonts::FontStore;
use crate::ir::{ChapterIr, MediaKind, MediaRef};
use crate::layout::{self, LayoutEnv};
use crate::package::{self, Package, SpineItem};
use crate::sanitize;
use crate::style::Stylesheet;
use crate::svg;
use crate::types::{
    ChapterLayout, ChapterSummary, DecodedImage, FlowLocation, FontMeta, FontProvider, LayoutKey,
    LayoutOptions, LinkTarget, Metadata, NotePreview, PageLayout, PageSpread, PaginationState,
    ResolvedTocEntry, SharedBytes, TocEntry,
};

const SMALL_BOOK_BYTES: u64 = 128 * 1024;
const DEFAULT_BYTES_PER_PAGE: f32 = 2_200.0;
const SMALL_ANCHOR_CHAPTER_BYTES: u64 = 64 * 1024;
const STYLESHEET_CACHE_LIMIT: usize = 256;
const MEDIA_SIZE_CACHE_LIMIT: usize = 4_096;
const MEDIA_SIZE_CACHE_KEY_MAX: usize = 512;

/// Byte-bounded LRU cache with cheap Arc values.
struct ByteLru<K, V> {
    map: FxHashMap<K, (V, usize)>,
    order: VecDeque<K>,
    bytes: usize,
    cap: usize,
}

impl<K: Eq + Hash + Clone, V: Clone> ByteLru<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            map: FxHashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            cap,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let value = self.map.get(key).map(|(v, _)| v.clone())?;
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
        Some(value)
    }

    fn insert(&mut self, key: K, value: V, bytes: usize) {
        let bytes = bytes.max(1);
        self.remove(&key);
        if self.cap == 0 || bytes > self.cap {
            return;
        }
        while self.bytes.saturating_add(bytes) > self.cap {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some((_, old_bytes)) = self.map.remove(&old) {
                self.bytes = self.bytes.saturating_sub(old_bytes);
            }
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.map.insert(key.clone(), (value, bytes));
        self.order.push_back(key);
    }

    fn remove(&mut self, key: &K) {
        if let Some((_, old_bytes)) = self.map.remove(key) {
            self.bytes = self.bytes.saturating_sub(old_bytes);
            self.order.retain(|k| k != key);
        }
    }
}

fn ir_cache_cap() -> usize {
    if cfg!(any(
        target_os = "ios",
        target_os = "android",
        target_arch = "wasm32"
    )) {
        4 * 1024 * 1024
    } else {
        8 * 1024 * 1024
    }
}

/// Parsed publication ready for pagination and rendering.
pub struct EpubBook {
    container: Container,
    package: Package,
    encryption: EncryptionInfo,
    fonts: FontStore,
    limits: Limits,
    stylesheets: Mutex<FxHashMap<String, Arc<Stylesheet>>>,
    ir_cache: Mutex<ByteLru<(u32, bool), Arc<ChapterIr>>>,
    image_cache: Mutex<ByteLru<(String, u32), Arc<DecodedImage>>>,
    media_size_cache: Mutex<FxHashMap<String, Option<(f32, f32)>>>,
    style_order: AtomicU32,
}

struct SpineItemInfo {
    path: String,
    fixed_layout: bool,
    spread: PageSpread,
    is_cover: bool,
}

fn check_cancel(cancel: Option<CancelFn<'_>>) -> Result<()> {
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn extension_of(path: &str) -> String {
    let lower = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    match file.rsplit_once('.') {
        Some((_, ext)) => ext.to_string(),
        None => String::new(),
    }
}

fn spine_is_standalone_image(item: &SpineItem) -> bool {
    let mt = item.media_type.trim().to_ascii_lowercase();
    if mt.starts_with("image/") {
        return true;
    }
    matches!(
        extension_of(&item.path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "svgz"
    )
}

fn spine_image_is_svg(item: &SpineItem) -> bool {
    let mt = item.media_type.trim().to_ascii_lowercase();
    mt == "image/svg+xml"
        || mt.contains("svg")
        || matches!(extension_of(&item.path).as_str(), "svg" | "svgz")
}

fn spine_item_info(item: &SpineItem) -> SpineItemInfo {
    SpineItemInfo {
        path: item.path.clone(),
        fixed_layout: item.fixed_layout,
        spread: item.spread,
        is_cover: item.is_cover,
    }
}

impl EpubBook {
    /// Open an EPUB container, parsing the package, DRM metadata, and TOC without inflating chapters.
    pub fn open(
        data: SharedBytes,
        limits: Limits,
        fonts: Arc<dyn FontProvider>,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<Arc<Self>> {
        check_cancel(cancel)?;
        let container = Container::open(data, limits, cancel)?;
        let package = package::parse_package(&container, cancel)?;
        let encryption = drm::inspect(&container, &package.opf_dir, cancel)?;
        let spine_paths: Vec<&str> = package
            .spine
            .iter()
            .map(|item| item.path.as_str())
            .collect();
        encryption.check_spine_drm(&container, &spine_paths, |path| {
            package
                .manifest
                .values()
                .any(|item| item.path == path && item.is_font())
        })?;
        check_cancel(cancel)?;
        Ok(Arc::new(Self {
            container,
            package,
            encryption,
            fonts: FontStore::new(fonts, limits),
            limits,
            stylesheets: Mutex::new(FxHashMap::default()),
            ir_cache: Mutex::new(ByteLru::new(ir_cache_cap())),
            image_cache: Mutex::new(ByteLru::new(limits.max_image_cache_bytes)),
            media_size_cache: Mutex::new(FxHashMap::default()),
            style_order: AtomicU32::new(0),
        }))
    }

    pub fn metadata(&self) -> &Metadata {
        &self.package.metadata
    }

    pub fn is_fixed_layout(&self) -> bool {
        self.package.metadata.fixed_layout
    }

    pub fn is_reflowable(&self) -> bool {
        self.package.has_reflowable_spine
    }

    pub fn spine_len(&self) -> usize {
        self.package.spine.len()
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn toc(&self) -> &[TocEntry] {
        &self.package.toc
    }

    fn load_raw_bytes(&self, path: &str) -> Option<Vec<u8>> {
        self.container
            .read_entry(path, self.limits.max_entry_bytes, None)
            .ok()
    }

    fn load_font_bytes(&self, src: &str) -> Option<Vec<u8>> {
        let mut bytes = if src
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            let max = usize::try_from(self.limits.max_font_bytes).unwrap_or(usize::MAX);
            crate::image::decode_data_uri(src, max)?.1
        } else {
            self.container
                .read_entry(src, self.limits.max_font_bytes, None)
                .ok()?
        };
        self.encryption.deobfuscate_font(
            src,
            &mut bytes,
            self.package.metadata.unique_identifier.as_deref(),
            &self.package.metadata.identifiers,
        );
        Some(bytes)
    }

    fn load_stylesheet(&self, path: &str, cancel: Option<CancelFn<'_>>) -> Option<Arc<Stylesheet>> {
        {
            let cache = lock_or_recover(&self.stylesheets);
            if let Some(sheet) = cache.get(path) {
                return Some(Arc::clone(sheet));
            }
        }
        let bytes = self
            .container
            .read_entry(path, self.limits.max_style_bytes, cancel)
            .ok()?;
        let css = sanitize::decode_text(&bytes);
        let mut order = self.style_order.fetch_add(1 << 20, Ordering::Relaxed);
        let sheet = Arc::new(Stylesheet::parse(&css, path, &self.limits, &mut order));
        let mut cache = lock_or_recover(&self.stylesheets);
        if cache.len() >= STYLESHEET_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(path.to_string(), Arc::clone(&sheet));
        Some(sheet)
    }

    fn probe_media_size_internal(&self, media: &MediaRef) -> Option<(f32, f32)> {
        match &media.kind {
            MediaKind::InlineSvg { xml, .. } => {
                let size = svg::probe_svg_size(xml)?;
                Some((size.width, size.height))
            }
            MediaKind::Path(path) => {
                let cacheable = path.len() <= MEDIA_SIZE_CACHE_KEY_MAX
                    && !path
                        .get(..5)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"));
                if cacheable {
                    let cache = lock_or_recover(&self.media_size_cache);
                    if let Some(cached) = cache.get(path) {
                        return *cached;
                    }
                }
                let result = self.probe_path_size(path);
                if cacheable {
                    let mut cache = lock_or_recover(&self.media_size_cache);
                    if cache.len() >= MEDIA_SIZE_CACHE_LIMIT {
                        cache.clear();
                    }
                    cache.insert(path.clone(), result);
                }
                result
            }
        }
    }

    fn probe_path_size(&self, path: &str) -> Option<(f32, f32)> {
        let lower = path
            .split(['?', '#'])
            .next()
            .unwrap_or(path)
            .to_ascii_lowercase();
        if lower.starts_with("data:") {
            let max = usize::try_from(self.limits.max_entry_bytes).unwrap_or(usize::MAX);
            let (mime, bytes) = crate::image::decode_data_uri(path, max)?;
            if mime.contains("svg") || lower.starts_with("data:image/svg+xml") {
                let xml = String::from_utf8_lossy(&bytes);
                let size = svg::probe_svg_size(&xml)?;
                return Some((size.width, size.height));
            }
            let (w, h) = crate::image::probe_dimensions(&bytes)?;
            return Some((w as f32, h as f32));
        }
        if lower.ends_with(".svg") || lower.ends_with(".svgz") {
            let bytes = self.load_raw_bytes(path)?;
            let xml = String::from_utf8_lossy(&bytes);
            let size = svg::probe_svg_size(&xml)?;
            return Some((size.width, size.height));
        }
        let head = self.container.read_head(path, 256 * 1024).ok()?;
        if let Some((w, h)) = crate::image::probe_dimensions(&head) {
            return Some((w as f32, h as f32));
        }
        let full = self.load_raw_bytes(path)?;
        let (w, h) = crate::image::probe_dimensions(&full)?;
        Some((w as f32, h as f32))
    }

    fn chapter_ir(
        &self,
        spine: u32,
        apply_author_styles: bool,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<Arc<ChapterIr>> {
        let key = (spine, apply_author_styles);
        {
            let mut cache = lock_or_recover(&self.ir_cache);
            if let Some(ir) = cache.get(&key) {
                return Ok(ir);
            }
        }
        let item = self
            .package
            .spine
            .get(spine as usize)
            .ok_or_else(|| Error::invalid("spine index out of range"))?;
        let bytes = self
            .container
            .read_entry(&item.path, self.limits.max_xhtml_bytes, cancel)?;
        let ir = self.parse_chapter_xhtml(
            spine,
            item.fixed_layout,
            &item.path,
            &bytes,
            apply_author_styles,
            cancel,
        )?;
        self.fonts.register_embedded(&ir.font_faces);
        let ir = Arc::new(ir);
        let approx = ir
            .approx_bytes
            .max(std::mem::size_of::<ChapterIr>().max(1024));
        let mut cache = lock_or_recover(&self.ir_cache);
        cache.insert(key, Arc::clone(&ir), approx);
        Ok(ir)
    }

    fn parse_chapter_xhtml(
        &self,
        spine_index: u32,
        is_fxl: bool,
        path: &str,
        bytes: &[u8],
        apply_author_styles: bool,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<ChapterIr> {
        let mut load_style =
            |href: &str| -> Option<Arc<Stylesheet>> { self.load_stylesheet(href, cancel) };
        let mut ctx = crate::xhtml::ChapterParseCtx {
            chapter_path: path,
            spine_index,
            package: &self.package,
            limits: &self.limits,
            apply_author_styles,
            is_fxl,
            load_stylesheet: &mut load_style,
            cancel,
        };
        crate::xhtml::parse_chapter(bytes, &mut ctx)
    }

    fn layout_spine_chapter(
        &self,
        spine_idx: usize,
        opts: &LayoutOptions,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<Arc<ChapterLayout>> {
        let item = self
            .package
            .spine
            .get(spine_idx)
            .ok_or_else(|| Error::invalid("spine index out of range"))?;
        let info = spine_item_info(item);
        let spine_u32 =
            u32::try_from(spine_idx).map_err(|_| Error::limit("spine index overflow"))?;
        let load_embedded = |src: &str| -> Option<Vec<u8>> { self.load_font_bytes(src) };
        let load_bytes = |path: &str| -> Option<Vec<u8>> { self.load_raw_bytes(path) };
        let probe =
            |media: &MediaRef| -> Option<(f32, f32)> { self.probe_media_size_internal(media) };
        let env = LayoutEnv {
            spine: spine_u32,
            is_cover_spine: info.is_cover,
            is_fxl: info.fixed_layout,
            spread: info.spread,
            opts,
            limits: &self.limits,
            default_lang: self.package.metadata.primary_language(),
            fonts: &self.fonts,
            load_embedded_font: &load_embedded,
            load_bytes: &load_bytes,
            probe_media_size: &probe,
            cancel,
        };
        let layout = if spine_is_standalone_image(item) {
            layout::layout_raw_image_chapter(spine_u32, &info.path, spine_image_is_svg(item), &env)?
        } else {
            let ir = self.chapter_ir(spine_u32, opts.publisher_styles, cancel)?;
            layout::layout_chapter(&ir, &env)?
        };
        Ok(Arc::new(layout))
    }

    /// Build an immutable paginated snapshot for the given options.
    pub fn layout(
        self: &Arc<Self>,
        opts: &LayoutOptions,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<EpubLayout> {
        check_cancel(cancel)?;
        let opts = opts.sanitized();
        let key = opts.cache_key();
        let spine_len = self.package.spine.len();
        let total_spine_bytes: u64 = self
            .package
            .spine
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.uncompressed_size));
        let exact = opts.eager || spine_len <= 1 || total_spine_bytes <= SMALL_BOOK_BYTES;
        let cache = Arc::new(Mutex::new(ByteLru::new(
            self.limits.max_chapter_cache_bytes,
        )));
        let mut summaries: Vec<Option<Arc<ChapterSummary>>> = vec![None; spine_len];
        let mut spine_counts: Vec<usize> = vec![0; spine_len];
        let mut spine_offsets: Vec<usize> = vec![0; spine_len];
        let mut laid_out = 0usize;
        let mut calibrated_bpp: Option<f32> = None;
        let store_layout = |idx: usize,
                            ch: &Arc<ChapterLayout>,
                            summaries: &mut [Option<Arc<ChapterSummary>>],
                            counts: &mut [usize]| {
            let summary = Arc::new(ChapterSummary::from_layout(ch));
            counts[idx] = ch.pages.len().max(1);
            let bytes = ch.approx_bytes.max(1024);
            let mut guard = lock_or_recover(&cache);
            guard.insert(idx as u32, Arc::clone(ch), bytes);
            summaries[idx] = Some(summary);
        };

        if exact {
            for i in 0..spine_len {
                check_cancel(cancel)?;
                let ch = self.layout_spine_chapter(i, &opts, cancel)?;
                store_layout(i, &ch, &mut summaries, &mut spine_counts);
                laid_out += 1;
            }
        } else if spine_len > 0 {
            let first = self.layout_spine_chapter(0, &opts, cancel)?;
            let cover_or_image_first = self.layout_looks_like_cover_or_image(0, &first);
            if !self.package.spine[0].fixed_layout
                && !spine_is_standalone_image(&self.package.spine[0])
                && let Some(bpp) = self.bytes_per_page(0, &first)
            {
                calibrated_bpp = Some(bpp);
            }
            store_layout(0, &first, &mut summaries, &mut spine_counts);
            laid_out = 1;
            if cover_or_image_first && spine_len > 1 {
                let second = self.layout_spine_chapter(1, &opts, cancel)?;
                if calibrated_bpp.is_none()
                    && !self.package.spine[1].fixed_layout
                    && !spine_is_standalone_image(&self.package.spine[1])
                {
                    calibrated_bpp = self.bytes_per_page(1, &second);
                }
                store_layout(1, &second, &mut summaries, &mut spine_counts);
                laid_out = 2;
            }
            let area_scale =
                ((opts.page_width_pt * opts.page_height_pt) / (420.0 * 595.0)).max(0.05);
            let font_scale_est = (12.0 / opts.font_size_pt.max(1.0)).powf(1.6);
            let default_bpp = (DEFAULT_BYTES_PER_PAGE * area_scale * font_scale_est).max(200.0);
            let bpp = calibrated_bpp.unwrap_or(default_bpp).max(200.0);
            for (i, slot) in spine_counts
                .iter_mut()
                .enumerate()
                .take(spine_len)
                .skip(laid_out)
            {
                let item = &self.package.spine[i];
                let count = if item.fixed_layout || spine_is_standalone_image(item) {
                    1
                } else {
                    let bytes = item.uncompressed_size as f32;
                    let est = (bytes / bpp).ceil();
                    let mut n = if est.is_finite() && est >= 1.0 {
                        est as usize
                    } else {
                        1
                    };
                    if n == 0 {
                        n = 1;
                    }
                    n.min(self.limits.max_pages_per_chapter).max(1)
                };
                *slot = count;
            }
        }
        let mut total_pages = 0usize;
        for i in 0..spine_len {
            spine_offsets[i] = total_pages;
            total_pages = total_pages.saturating_add(spine_counts[i].max(1));
        }
        if total_pages > self.limits.max_pages {
            return Err(Error::limit(format!(
                "publication page count {total_pages} exceeds limit {}",
                self.limits.max_pages
            )));
        }
        let state = if exact {
            PaginationState::Exact
        } else {
            PaginationState::Provisional {
                laid_out,
                total_spine: spine_len,
            }
        };
        Ok(EpubLayout {
            book: Arc::clone(self),
            opts,
            key,
            state,
            spine_offsets,
            spine_counts,
            total_pages,
            summaries,
            cache,
            #[cfg(not(target_arch = "wasm32"))]
            in_flight: Arc::new(Mutex::new(FxHashMap::default())),
        })
    }

    fn bytes_per_page(&self, spine: usize, ch: &ChapterLayout) -> Option<f32> {
        let pages = ch.pages.len();
        if pages == 0 {
            return None;
        }
        let item = self.package.spine.get(spine)?;
        let bytes = item.uncompressed_size as f32;
        if bytes <= 0.0 {
            return None;
        }
        Some((bytes / pages as f32).max(200.0))
    }

    fn layout_looks_like_cover_or_image(&self, spine: usize, ch: &ChapterLayout) -> bool {
        if self
            .package
            .spine
            .get(spine)
            .is_some_and(|s| s.is_cover || spine_is_standalone_image(s))
        {
            return true;
        }
        ch.pages.len() == 1
            && ch.pages[0].glyphs.is_empty()
            && ch.pages[0].links.is_empty()
            && !ch.pages[0].images.is_empty()
    }

    pub fn decode_image(
        &self,
        key: &str,
        max_dim: Option<u32>,
        cancel: Option<CancelFn<'_>>,
    ) -> Option<Arc<DecodedImage>> {
        let dim_key = max_dim.unwrap_or(0);
        let cache_key = (key.to_string(), dim_key);
        {
            let mut cache = lock_or_recover(&self.image_cache);
            if let Some(img) = cache.get(&cache_key) {
                return Some(img);
            }
        }
        if let Some(f) = cancel
            && f()
        {
            return None;
        }
        let bytes = if key
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            let max = usize::try_from(self.limits.max_entry_bytes).unwrap_or(usize::MAX);
            crate::image::decode_data_uri(key, max)?.1
        } else {
            self.container
                .read_entry(key, self.limits.max_entry_bytes, cancel)
                .ok()?
        };
        let decoded = crate::image::decode_raster(&bytes, &self.limits, max_dim, cancel).ok()?;
        let img = Arc::new(decoded);
        let approx = img.rgba.len().max(64)
            + std::mem::size_of::<DecodedImage>()
            + cache_key.0.len()
            + std::mem::size_of::<u32>();
        let mut cache = lock_or_recover(&self.image_cache);
        cache.insert(cache_key, Arc::clone(&img), approx);
        Some(img)
    }

    pub fn glyph_outline(&self, font_id: u32, gid: u32) -> Option<Arc<kurbo::BezPath>> {
        self.fonts.glyph_outline(font_id, gid)
    }

    pub fn font_meta(&self, font_id: u32) -> Option<FontMeta> {
        self.fonts.meta(font_id)
    }

    pub fn all_font_meta(&self) -> Vec<FontMeta> {
        self.fonts.all_meta()
    }

    pub fn extract_note(
        &self,
        spine: u32,
        anchor: &str,
        cancel: Option<CancelFn<'_>>,
    ) -> Option<(Option<String>, String)> {
        let item = self.package.spine.get(spine as usize)?;
        let bytes = self
            .container
            .read_entry(&item.path, self.limits.max_xhtml_bytes, cancel)
            .ok()?;
        crate::xhtml::extract_note_preview(&bytes, anchor, &self.limits, cancel)
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct InFlight {
    state: Mutex<Option<Result<Arc<ChapterLayout>>>>,
    ready: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
struct InFlightGuard<'a> {
    map: &'a Mutex<FxHashMap<u32, Arc<InFlight>>>,
    key: u32,
    slot: Arc<InFlight>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        {
            let mut map = lock_or_recover(self.map);
            map.remove(&self.key);
        }
        let mut state = lock_or_recover(&self.slot.state);
        if state.is_none() {
            *state = Some(Err(Error::invalid("chapter layout interrupted")));
            self.slot.ready.notify_all();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn wait_in_flight(slot: &InFlight, cancel: Option<CancelFn<'_>>) -> Result<Arc<ChapterLayout>> {
    let mut state = lock_or_recover(&slot.state);
    loop {
        if let Some(result) = state.as_ref() {
            return result.clone();
        }
        if cancel.is_some_and(|f| f()) {
            return Err(Error::Cancelled);
        }
        let (next, _timeout) = slot
            .ready
            .wait_timeout(state, std::time::Duration::from_millis(50))
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = next;
    }
}

/// Immutable paginated snapshot of a publication under one set of layout options.
pub struct EpubLayout {
    book: Arc<EpubBook>,
    opts: LayoutOptions,
    key: LayoutKey,
    state: PaginationState,
    spine_offsets: Vec<usize>,
    spine_counts: Vec<usize>,
    total_pages: usize,
    summaries: Vec<Option<Arc<ChapterSummary>>>,
    cache: Arc<Mutex<ByteLru<u32, Arc<ChapterLayout>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    in_flight: Arc<Mutex<FxHashMap<u32, Arc<InFlight>>>>,
}

impl EpubLayout {
    pub fn book(&self) -> &Arc<EpubBook> {
        &self.book
    }

    pub fn options(&self) -> &LayoutOptions {
        &self.opts
    }

    pub fn pagination_state(&self) -> PaginationState {
        self.state
    }

    pub fn page_count(&self) -> usize {
        self.total_pages
    }

    fn spine_for_page(&self, page: usize) -> Option<(usize, usize)> {
        if page >= self.total_pages || self.spine_offsets.is_empty() {
            return None;
        }
        let idx = self
            .spine_offsets
            .partition_point(|&start| start <= page)
            .saturating_sub(1);
        let idx = idx.min(self.spine_counts.len().saturating_sub(1));
        let local = page.saturating_sub(self.spine_offsets[idx]);
        Some((idx, local))
    }

    fn cached_chapter(&self, spine: usize) -> Option<Arc<ChapterLayout>> {
        let mut cache = lock_or_recover(&self.cache);
        cache.get(&(spine as u32))
    }

    fn chapter_layout(
        &self,
        spine: usize,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<Arc<ChapterLayout>> {
        if let Some(cached) = self.cached_chapter(spine) {
            return Ok(cached);
        }
        let key = u32::try_from(spine).map_err(|_| Error::limit("spine index overflow"))?;
        #[cfg(target_arch = "wasm32")]
        {
            let ch = self.book.layout_spine_chapter(spine, &self.opts, cancel)?;
            let bytes = ch.approx_bytes.max(1024);
            let mut cache = lock_or_recover(&self.cache);
            cache.insert(key, Arc::clone(&ch), bytes);
            Ok(ch)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let existing = {
                let map = lock_or_recover(&self.in_flight);
                map.get(&key).cloned()
            };
            if let Some(slot) = existing {
                return wait_in_flight(&slot, cancel);
            }
            let slot = Arc::new(InFlight {
                state: Mutex::new(None),
                ready: Condvar::new(),
            });
            let mut wait_slot: Option<Arc<InFlight>> = None;
            {
                let mut map = lock_or_recover(&self.in_flight);
                if let Some(existing) = map.get(&key) {
                    wait_slot = Some(Arc::clone(existing));
                } else {
                    map.insert(key, Arc::clone(&slot));
                }
            }
            if let Some(existing) = wait_slot {
                return wait_in_flight(&existing, cancel);
            }
            let _guard = InFlightGuard {
                map: self.in_flight.as_ref(),
                key,
                slot: Arc::clone(&slot),
            };
            let result = if let Some(cached) = self.cached_chapter(spine) {
                Ok(cached)
            } else {
                self.book
                    .layout_spine_chapter(spine, &self.opts, cancel)
                    .inspect(|ch| {
                        let bytes = ch.approx_bytes.max(1024);
                        let mut cache = lock_or_recover(&self.cache);
                        cache.insert(key, Arc::clone(ch), bytes);
                    })
            };
            {
                let mut state = lock_or_recover(&slot.state);
                *state = Some(match &result {
                    Ok(ch) => Ok(Arc::clone(ch)),
                    Err(err) => Err(err.clone()),
                });
                slot.ready.notify_all();
            }
            result
        }
    }

    pub fn page_size(&self, page: usize) -> Option<(f32, f32)> {
        let (spine, local) = self.spine_for_page(page)?;
        if let Some(summary) = self.summaries.get(spine).and_then(|s| s.as_ref()) {
            if let Some(size) = summary.page_sizes.get(local) {
                return Some(*size);
            }
            if let Some(size) = summary.page_sizes.last() {
                return Some(*size);
            }
        }
        if self
            .book
            .package
            .spine
            .get(spine)
            .is_some_and(|item| item.fixed_layout)
            && let Ok(ch) = self.chapter_layout(spine, None)
            && let Some(p) = ch.pages.get(local.min(ch.pages.len().saturating_sub(1)))
        {
            return Some((p.width, p.height));
        }
        Some((self.opts.page_width_pt, self.opts.page_height_pt))
    }

    pub fn chapter_page(
        &self,
        page: usize,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<(Arc<ChapterLayout>, usize)> {
        let (spine, local) = self
            .spine_for_page(page)
            .ok_or_else(|| Error::invalid("page index out of range"))?;
        let ch = self.chapter_layout(spine, cancel)?;
        let local = if ch.pages.is_empty() {
            0
        } else {
            local.min(ch.pages.len() - 1)
        };
        Ok((ch, local))
    }

    pub fn page(&self, page: usize, cancel: Option<CancelFn<'_>>) -> Result<PageLayout> {
        let (ch, local) = self.chapter_page(page, cancel)?;
        ch.pages
            .get(local)
            .cloned()
            .ok_or_else(|| Error::invalid("missing page layout"))
    }

    pub fn reflow(&self, opts: &LayoutOptions, cancel: Option<CancelFn<'_>>) -> Result<Self> {
        self.book.layout(opts, cancel)
    }

    pub fn settle_pagination(&self, cancel: Option<CancelFn<'_>>) -> Result<Option<Self>> {
        if self.state == PaginationState::Exact {
            return Ok(None);
        }
        let spine_len = self.book.spine_len();
        let mut summaries: Vec<Option<Arc<ChapterSummary>>> = Vec::with_capacity(spine_len);
        let mut spine_counts: Vec<usize> = vec![0; spine_len];
        let mut spine_offsets: Vec<usize> = vec![0; spine_len];
        let mut total_pages = 0usize;
        for i in 0..spine_len {
            check_cancel(cancel)?;
            if let Some(existing) = self.summaries.get(i).and_then(|s| s.clone()) {
                spine_counts[i] = existing.page_count.max(1);
                summaries.push(Some(existing));
            } else {
                let ch = self.chapter_layout(i, cancel)?;
                let summary = Arc::new(ChapterSummary::from_layout(&ch));
                spine_counts[i] = ch.pages.len().max(1);
                summaries.push(Some(summary));
            }
            spine_offsets[i] = total_pages;
            total_pages = total_pages.saturating_add(spine_counts[i].max(1));
            if total_pages > self.book.limits.max_pages {
                return Err(Error::limit(format!(
                    "publication page count exceeds limit {}",
                    self.book.limits.max_pages
                )));
            }
        }
        check_cancel(cancel)?;
        Ok(Some(Self {
            book: Arc::clone(&self.book),
            opts: self.opts.clone(),
            key: self.key.clone(),
            state: PaginationState::Exact,
            spine_offsets,
            spine_counts,
            total_pages,
            summaries,
            cache: Arc::clone(&self.cache),
            #[cfg(not(target_arch = "wasm32"))]
            in_flight: Arc::clone(&self.in_flight),
        }))
    }

    pub fn anchor_at(&self, page: usize, top: Option<f32>) -> FlowLocation {
        if self.total_pages == 0 {
            return FlowLocation::default();
        }
        let page = page.min(self.total_pages - 1);
        let Some((spine, local)) = self.spine_for_page(page) else {
            return FlowLocation::default();
        };
        if let Some(ch) = self.cached_chapter(spine)
            && let Some(pl) = ch.pages.get(local)
        {
            return flow_from_page(pl, spine as u32, top);
        }
        if let Some(summary) = self.summaries.get(spine).and_then(|s| s.as_ref())
            && let Some(start) = summary.page_starts.get(local)
        {
            return start.clone();
        }
        FlowLocation {
            spine: spine as u32,
            ..FlowLocation::default()
        }
    }

    pub fn locate(&self, loc: &FlowLocation) -> Option<(usize, Option<f32>)> {
        let spine = loc.spine as usize;
        if spine >= self.spine_counts.len() {
            return None;
        }
        let base = self.spine_offsets.get(spine).copied().unwrap_or(0);
        if let Some(summary) = self.summaries.get(spine).and_then(|s| s.as_ref()) {
            if let Some(anchor) = &loc.anchor
                && let Some(&(local, y)) = summary.anchors.get(anchor)
            {
                let page = (base + local).min(self.total_pages.saturating_sub(1));
                return Some((page, Some(y)));
            }
            if let Ok(ch) = self.chapter_layout(spine, None)
                && let Some(found) = locate_in_chapter(&ch, loc)
            {
                return Some((base + found.0, found.1));
            }
            let local = summary_page_for_start(&summary.page_starts, loc);
            let page = (base + local).min(self.total_pages.saturating_sub(1));
            return Some((page, None));
        }
        let ch = self.chapter_layout(spine, None).ok()?;
        if let Some(found) = locate_in_chapter(&ch, loc) {
            return Some((base + found.0, found.1));
        }
        let local = summary_page_for_start(
            &ch.pages.iter().map(|p| p.start.clone()).collect::<Vec<_>>(),
            loc,
        );
        let page = (base + local).min(self.total_pages.saturating_sub(1));
        Some((page, None))
    }

    pub fn resolve_internal_link(
        &self,
        spine: u32,
        anchor: Option<&str>,
    ) -> Option<(usize, Option<f32>)> {
        let idx = spine as usize;
        if idx >= self.spine_counts.len() {
            return None;
        }
        let base = self.spine_offsets.get(idx).copied().unwrap_or(0);
        if let Some(summary) = self.summaries.get(idx).and_then(|s| s.as_ref()) {
            if let Some(anchor) = anchor {
                if let Some(&(local, y)) = summary.anchors.get(anchor) {
                    let page = (base + local).min(self.total_pages.saturating_sub(1));
                    return Some((page, Some(y)));
                }
                if let Some(ch) = self.cached_chapter(idx)
                    && let Some(&(local, y)) = ch.anchors.get(anchor)
                {
                    let page = (base + local).min(self.total_pages.saturating_sub(1));
                    return Some((page, Some(y)));
                }
            }
            return Some((base.min(self.total_pages.saturating_sub(1)), None));
        }
        if let Some(anchor) = anchor {
            if let Some(ch) = self.cached_chapter(idx) {
                if let Some(&(local, y)) = ch.anchors.get(anchor) {
                    let page = (base + local).min(self.total_pages.saturating_sub(1));
                    return Some((page, Some(y)));
                }
                return Some((base.min(self.total_pages.saturating_sub(1)), None));
            }
            if matches!(self.state, PaginationState::Provisional { .. }) {
                return Some((base.min(self.total_pages.saturating_sub(1)), None));
            }
            let small = self.book.package.spine.get(idx).is_some_and(|item| {
                item.uncompressed_size <= SMALL_ANCHOR_CHAPTER_BYTES || item.fixed_layout
            });
            if small
                && let Ok(ch) = self.chapter_layout(idx, None)
                && let Some(&(local, y)) = ch.anchors.get(anchor)
            {
                let page = (base + local).min(self.total_pages.saturating_sub(1));
                return Some((page, Some(y)));
            }
        }
        Some((base.min(self.total_pages.saturating_sub(1)), None))
    }

    pub fn outline(&self) -> Vec<ResolvedTocEntry> {
        resolve_outline(&self.book.package.toc, self)
    }

    pub fn note_preview(
        &self,
        page: usize,
        link_index: usize,
        cancel: Option<CancelFn<'_>>,
    ) -> Option<NotePreview> {
        let (ch, local) = self.chapter_page(page, cancel).ok()?;
        let page_layout = ch.pages.get(local)?;
        let link = page_layout.links.get(link_index)?;
        if !link.is_noteref {
            return None;
        }
        let LinkTarget::Internal {
            spine,
            anchor: Some(anchor),
        } = &link.target
        else {
            return None;
        };
        let (title, text) = self.book.extract_note(*spine, anchor, cancel)?;
        let resolved = self.resolve_internal_link(*spine, Some(anchor));
        Some(NotePreview {
            title,
            text,
            page: resolved.map(|(p, _)| p),
            top: resolved.and_then(|(_, t)| t),
        })
    }
}

fn flow_from_page(pl: &PageLayout, spine: u32, top: Option<f32>) -> FlowLocation {
    if let Some(y) = top {
        let anchor = pl
            .anchors
            .iter()
            .min_by(|a, b| {
                let da = (a.1 - y).abs();
                let db = (b.1 - y).abs();
                da.total_cmp(&db)
            })
            .filter(|(_, ay)| (*ay - y).abs() <= 24.0)
            .map(|(name, _)| name.clone());
        // At a boundary between two adjacent block spans (y equal to the next
        // block's y_top and the previous block's y_bottom), anchor to the block
        // that starts at or above y, preferring the lowest such block, rather
        // than whichever span happens to come first in layout order.
        let in_range = || {
            pl.blocks
                .iter()
                .filter(move |b| y >= b.y_top - 0.5 && y < b.y_bottom + 0.5)
        };
        let span = in_range()
            .filter(|b| b.y_top <= y + 0.001)
            .max_by(|a, b| a.y_top.total_cmp(&b.y_top))
            .or_else(|| in_range().min_by(|a, b| a.y_top.total_cmp(&b.y_top)));
        if let Some(span) = span {
            return FlowLocation {
                spine,
                block: span.block,
                char_offset: span.char_start,
                anchor: anchor.or_else(|| {
                    pl.anchors
                        .iter()
                        .find(|(_, ay)| (*ay - span.y_top).abs() < 0.6)
                        .map(|(name, _)| name.clone())
                }),
            };
        }
        if let Some((name, _)) = pl.anchors.iter().find(|(_, ay)| (*ay - y).abs() <= 1.0) {
            return FlowLocation {
                spine,
                anchor: Some(name.clone()),
                ..FlowLocation::default()
            };
        }
    }
    pl.start.clone()
}

fn locate_in_chapter(ch: &ChapterLayout, loc: &FlowLocation) -> Option<(usize, Option<f32>)> {
    if let Some(anchor) = &loc.anchor
        && let Some(&(local, y)) = ch.anchors.get(anchor)
    {
        return Some((local, Some(y)));
    }
    let mut best_page: usize = 0;
    let mut top: Option<f32> = None;
    for (pi, page) in ch.pages.iter().enumerate() {
        if page_starts_before(loc, &page.start) {
            break;
        }
        best_page = pi;
        for span in &page.blocks {
            if span.block == loc.block
                && loc.char_offset >= span.char_start
                && loc.char_offset <= span.char_end.max(span.char_start)
            {
                top = Some(span.y_top);
            }
        }
    }
    if top.is_none()
        && let Some(page) = ch.pages.get(best_page)
    {
        for span in &page.blocks {
            if span.block == loc.block {
                top = Some(span.y_top);
                break;
            }
        }
    }
    if ch.pages.is_empty() {
        None
    } else {
        Some((best_page, top))
    }
}

fn page_starts_before(loc: &FlowLocation, start: &FlowLocation) -> bool {
    if loc.block < start.block {
        return true;
    }
    loc.block == start.block && loc.char_offset < start.char_offset
}

fn summary_page_for_start(starts: &[FlowLocation], loc: &FlowLocation) -> usize {
    let mut best = 0usize;
    for (i, start) in starts.iter().enumerate() {
        if page_starts_before(loc, start) {
            break;
        }
        best = i;
    }
    best
}

fn resolve_outline(entries: &[TocEntry], layout: &EpubLayout) -> Vec<ResolvedTocEntry> {
    entries
        .iter()
        .map(|entry| {
            let (page, top) = match entry
                .spine
                .and_then(|spine| layout.resolve_internal_link(spine, entry.anchor.as_deref()))
            {
                Some((p, t)) => (Some(p), t),
                None => (None, None),
            };
            ResolvedTocEntry {
                title: entry.title.clone(),
                page,
                top,
                external_uri: entry.external_uri.clone(),
                children: resolve_outline(&entry.children, layout),
            }
        })
        .collect()
}
