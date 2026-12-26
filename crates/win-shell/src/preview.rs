//! Platform-independent multi-page preview session: state, navigation, zoom, DPI scaling,
//! toolbar layout/hit-testing, scrolling, and single-page cached BGRA32 rendering.

use std::sync::Arc;
use std::time::Duration;

use reader_core::{CancelToken, Document, PixelRect, RenderRequest};

use crate::dib::{BgraBitmap, fit_within, rgba_to_bgra_premultiplied};
use crate::error::ShellError;
use crate::limits::{
    DEFAULT_DPI, DEFAULT_PREVIEW_TIMEOUT, MAX_DPI, MAX_PREVIEW_PIXELS, MAX_PREVIEW_SIDE, MAX_ZOOM, MIN_DPI, MIN_ZOOM,
    ZOOM_STEP,
};
use crate::stream::run_with_deadline;

/// How the preview pane sizes the active page inside its content area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMode {
    /// Whole page visible with a small margin.
    FitPage,
    /// Page spans the content width (minus margin); scroll vertically to read.
    FitWidth,
    /// Explicit zoom factor relative to 100% physical size (`dpi / 72` px per PDF point).
    Factor(f64),
}

/// Lifecycle state of a [`PreviewSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewStatus {
    Empty,
    Ready,
    Error(ShellError),
}

/// Safety bounds for [`PreviewSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewOptions {
    pub max_side: u32,
    pub max_pixels: u64,
    pub timeout: Duration,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            max_side: MAX_PREVIEW_SIDE,
            max_pixels: MAX_PREVIEW_PIXELS,
            timeout: DEFAULT_PREVIEW_TIMEOUT,
        }
    }
}

/// Interactive button in the compact preview toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarButton {
    PrevPage,
    NextPage,
    ZoomOut,
    ZoomIn,
    FitPage,
}

/// Axis-aligned integer rectangle in physical client pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ToolbarRect {
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Keyboard / UI action applied to a [`PreviewSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewAction {
    PrevPage,
    NextPage,
    FirstPage,
    LastPage,
    ZoomIn,
    ZoomOut,
    FitPage,
    FitWidth,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

/// Computed layout for the active page inside the preview window (physical pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewLayout {
    pub toolbar_height: u32,
    pub content_w: u32,
    pub content_h: u32,
    pub render_w: u32,
    pub render_h: u32,
    pub scale: f64,
    /// Top-left of the rendered page in client coordinates (may be negative when scrolled).
    pub dest_x: i32,
    pub dest_y: i32,
    pub max_scroll_x: i32,
    pub max_scroll_y: i32,
}

struct CachedPage {
    page: usize,
    width: u32,
    height: u32,
    bitmap: Arc<BgraBitmap>,
}

struct CachedFailure {
    page: usize,
    width: u32,
    height: u32,
    error: ShellError,
}

/// Stateful, single-page-cached preview controller shared between the Windows `IPreviewHandler`
/// shim and headless cross-platform tests.
pub struct PreviewSession {
    options: PreviewOptions,
    doc: Option<Document>,
    page_count: usize,
    current_page: usize,
    viewport: (u32, u32),
    dpi: u32,
    zoom_mode: ZoomMode,
    scroll_x: i32,
    scroll_y: i32,
    wheel_accum: i32,
    cached: Option<CachedPage>,
    cached_failure: Option<CachedFailure>,
    background_rgb: [u8; 3],
    text_rgb: [u8; 3],
    status: PreviewStatus,
}

impl PreviewSession {
    pub fn new(options: PreviewOptions) -> Self {
        Self {
            options,
            doc: None,
            page_count: 0,
            current_page: 0,
            viewport: (0, 0),
            dpi: DEFAULT_DPI,
            zoom_mode: ZoomMode::FitPage,
            scroll_x: 0,
            scroll_y: 0,
            wheel_accum: 0,
            cached: None,
            cached_failure: None,
            background_rgb: [240, 240, 240],
            text_rgb: [32, 32, 32],
            status: PreviewStatus::Empty,
        }
    }

    /// Opens a PDF from owned bytes, resetting navigation, zoom, scroll, and the render cache.
    pub fn load_bytes(&mut self, bytes: Vec<u8>, cancel: &CancelToken) -> Result<usize, ShellError> {
        self.unload();
        if cancel.is_cancelled() {
            self.status = PreviewStatus::Error(ShellError::Cancelled);
            return Err(ShellError::Cancelled);
        }
        if bytes.is_empty() {
            self.status = PreviewStatus::Error(ShellError::Empty);
            return Err(ShellError::Empty);
        }
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Document::from_bytes(bytes, None)))
            .map_err(|_| ShellError::Panicked)
            .and_then(|r| r.map_err(ShellError::from));
        match opened {
            Ok(doc) => {
                let count = doc.page_count();
                if count == 0 {
                    self.status = PreviewStatus::Error(ShellError::NoPages);
                    return Err(ShellError::NoPages);
                }
                self.doc = Some(doc);
                self.page_count = count;
                self.current_page = 0;
                self.status = PreviewStatus::Ready;
                Ok(count)
            }
            Err(e) => {
                self.status = PreviewStatus::Error(e.clone());
                Err(e)
            }
        }
    }

    /// Drops the document and cached bitmap, returning to [`PreviewStatus::Empty`].
    pub fn unload(&mut self) {
        self.doc = None;
        self.page_count = 0;
        self.current_page = 0;
        self.zoom_mode = ZoomMode::FitPage;
        self.scroll_x = 0;
        self.scroll_y = 0;
        self.wheel_accum = 0;
        self.cached = None;
        self.cached_failure = None;
        self.status = PreviewStatus::Empty;
    }

    /// Records a load/read error so the preview pane can display a clean message.
    pub fn set_error(&mut self, err: ShellError) {
        self.unload();
        self.status = PreviewStatus::Error(err);
    }

    pub fn status(&self) -> &PreviewStatus {
        &self.status
    }

    pub fn error_message(&self) -> Option<&'static str> {
        match &self.status {
            PreviewStatus::Error(e) => Some(e.user_message()),
            _ => None,
        }
    }

    pub fn page(&self) -> usize {
        self.current_page
    }

    pub fn page_count(&self) -> usize {
        self.page_count
    }

    pub fn viewport(&self) -> (u32, u32) {
        self.viewport
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    pub fn zoom_mode(&self) -> ZoomMode {
        self.zoom_mode
    }

    pub fn scroll(&self) -> (i32, i32) {
        (self.scroll_x, self.scroll_y)
    }

    pub fn background_rgb(&self) -> [u8; 3] {
        self.background_rgb
    }

    pub fn text_rgb(&self) -> [u8; 3] {
        self.text_rgb
    }

    pub fn set_colors(&mut self, bg: Option<[u8; 3]>, text: Option<[u8; 3]>) -> bool {
        let mut changed = false;
        if let Some(c) = bg
            && self.background_rgb != c
        {
            self.background_rgb = c;
            changed = true;
        }
        if let Some(c) = text
            && self.text_rgb != c
        {
            self.text_rgb = c;
            changed = true;
        }
        changed
    }

    pub fn set_viewport(&mut self, width: u32, height: u32) -> bool {
        if self.viewport == (width, height) {
            return false;
        }
        self.viewport = (width, height);
        self.clamp_scroll();
        true
    }

    pub fn set_dpi(&mut self, dpi: u32) -> bool {
        let clamped = dpi.clamp(MIN_DPI, MAX_DPI);
        if self.dpi == clamped {
            return false;
        }
        self.dpi = clamped;
        self.clamp_scroll();
        true
    }

    pub fn go_to_page(&mut self, page: usize) -> bool {
        if self.page_count == 0 {
            return false;
        }
        let target = page.min(self.page_count - 1);
        if target == self.current_page {
            return false;
        }
        self.current_page = target;
        self.scroll_x = 0;
        self.scroll_y = 0;
        self.wheel_accum = 0;
        true
    }

    pub fn next_page(&mut self) -> bool {
        if self.page_count == 0 || self.current_page + 1 >= self.page_count {
            return false;
        }
        self.go_to_page(self.current_page + 1)
    }

    pub fn prev_page(&mut self) -> bool {
        if self.current_page == 0 {
            return false;
        }
        self.go_to_page(self.current_page - 1)
    }

    pub fn first_page(&mut self) -> bool {
        self.go_to_page(0)
    }

    pub fn last_page(&mut self) -> bool {
        if self.page_count == 0 {
            return false;
        }
        self.go_to_page(self.page_count - 1)
    }

    /// Current zoom factor relative to 100% (`dpi / 72` px/pt).
    pub fn effective_zoom(&self) -> f64 {
        let base = f64::from(self.dpi) / 72.0;
        if let Some(layout) = self.layout() {
            (layout.scale / base).clamp(MIN_ZOOM, MAX_ZOOM)
        } else if let ZoomMode::Factor(f) = self.zoom_mode {
            f
        } else {
            1.0
        }
    }

    pub fn set_zoom_factor(&mut self, factor: f64) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let clamped = factor.clamp(MIN_ZOOM, MAX_ZOOM);
        let next = ZoomMode::Factor(clamped);
        if self.zoom_mode == next {
            return false;
        }
        self.zoom_mode = next;
        self.clamp_scroll();
        true
    }

    pub fn zoom_in(&mut self) -> bool {
        let cur = self.effective_zoom();
        self.set_zoom_factor(cur * ZOOM_STEP)
    }

    pub fn zoom_out(&mut self) -> bool {
        let cur = self.effective_zoom();
        self.set_zoom_factor(cur / ZOOM_STEP)
    }

    pub fn fit_page(&mut self) -> bool {
        if self.zoom_mode == ZoomMode::FitPage && self.scroll_x == 0 && self.scroll_y == 0 {
            return false;
        }
        self.zoom_mode = ZoomMode::FitPage;
        self.scroll_x = 0;
        self.scroll_y = 0;
        true
    }

    pub fn fit_width(&mut self) -> bool {
        if self.zoom_mode == ZoomMode::FitWidth {
            return false;
        }
        self.zoom_mode = ZoomMode::FitWidth;
        self.scroll_x = 0;
        self.clamp_scroll();
        true
    }

    pub fn scroll_by(&mut self, dx: i32, dy: i32) -> bool {
        let Some(layout) = self.layout() else { return false };
        let nx = self.scroll_x.saturating_add(dx).clamp(0, layout.max_scroll_x);
        let ny = self.scroll_y.saturating_add(dy).clamp(0, layout.max_scroll_y);
        if (nx, ny) == (self.scroll_x, self.scroll_y) {
            return false;
        }
        self.scroll_x = nx;
        self.scroll_y = ny;
        true
    }

    /// Handles a mouse wheel delta (`delta_y > 0` is wheel-up / away from user, matching Win32
    /// `WM_MOUSEWHEEL`, where one standard detent is `WHEEL_DELTA = 120`). Sub-detent precision
    /// touchpad deltas are accumulated (resetting on direction reversal) so a tiny gesture does
    /// not flip a whole page per message. With `ctrl`, zooms; otherwise scrolls vertically and
    /// advances/rewinds a page when already at the edge.
    pub fn wheel_scroll(&mut self, delta_y: i32, ctrl: bool) -> bool {
        const WHEEL_DELTA: i32 = 120;
        if delta_y == 0 || self.page_count == 0 {
            return false;
        }
        if (self.wheel_accum > 0 && delta_y < 0) || (self.wheel_accum < 0 && delta_y > 0) {
            self.wheel_accum = 0;
        }
        self.wheel_accum = self.wheel_accum.saturating_add(delta_y);
        let raw_notches = self.wheel_accum / WHEEL_DELTA;
        if raw_notches == 0 {
            return false;
        }
        self.wheel_accum %= WHEEL_DELTA;
        if ctrl {
            return if raw_notches > 0 { self.zoom_in() } else { self.zoom_out() };
        }
        let step = ((48 * self.dpi) / DEFAULT_DPI).max(16) as i32;
        let notches = raw_notches.unsigned_abs().min(16) as i32;
        let dy = if raw_notches > 0 { -step.saturating_mul(notches) } else { step.saturating_mul(notches) };
        if self.scroll_by(0, dy) {
            return true;
        }
        if raw_notches > 0 {
            self.prev_page()
        } else {
            self.next_page()
        }
    }

    pub fn apply(&mut self, action: PreviewAction) -> bool {
        let step = ((48 * self.dpi) / DEFAULT_DPI).max(16) as i32;
        match action {
            PreviewAction::PrevPage => self.prev_page(),
            PreviewAction::NextPage => self.next_page(),
            PreviewAction::FirstPage => self.first_page(),
            PreviewAction::LastPage => self.last_page(),
            PreviewAction::ZoomIn => self.zoom_in(),
            PreviewAction::ZoomOut => self.zoom_out(),
            PreviewAction::FitPage => self.fit_page(),
            PreviewAction::FitWidth => self.fit_width(),
            PreviewAction::ScrollUp => self.scroll_by(0, -step) || self.prev_page(),
            PreviewAction::ScrollDown => self.scroll_by(0, step) || self.next_page(),
            PreviewAction::ScrollLeft => self.scroll_by(-step, 0),
            PreviewAction::ScrollRight => self.scroll_by(step, 0),
        }
    }

    pub fn apply_button(&mut self, button: ToolbarButton) -> bool {
        match button {
            ToolbarButton::PrevPage => self.prev_page(),
            ToolbarButton::NextPage => self.next_page(),
            ToolbarButton::ZoomOut => self.zoom_out(),
            ToolbarButton::ZoomIn => self.zoom_in(),
            ToolbarButton::FitPage => self.fit_page(),
        }
    }

    /// DPI-scaled height of the compact top toolbar, or `0` if the viewport is too short.
    pub fn toolbar_height(&self) -> u32 {
        let h = ((28 * self.dpi) / DEFAULT_DPI).max(22);
        if self.viewport.1 >= h.saturating_mul(3) && self.viewport.0 >= 120 { h } else { 0 }
    }

    /// Returns the clickable toolbar button rectangles and the page-label rectangle.
    pub fn toolbar_buttons(&self) -> (Vec<(ToolbarButton, ToolbarRect)>, Option<ToolbarRect>) {
        let th = self.toolbar_height() as i32;
        if th == 0 || self.page_count == 0 {
            return (Vec::new(), None);
        }
        let vw = self.viewport.0.min(i32::MAX as u32) as i32;
        let pad = ((4 * self.dpi) / DEFAULT_DPI).max(2) as i32;
        let bw = ((26 * self.dpi) / DEFAULT_DPI).max(20) as i32;
        let fit_w = ((36 * self.dpi) / DEFAULT_DPI).max(28) as i32;
        let top = pad;
        let bottom = (th - pad).max(top + 1);

        let mut buttons = Vec::with_capacity(5);
        let prev = ToolbarRect { left: pad, top, right: pad + bw, bottom };
        let next = ToolbarRect { left: prev.right + pad, top, right: prev.right + pad + bw, bottom };
        buttons.push((ToolbarButton::PrevPage, prev));
        buttons.push((ToolbarButton::NextPage, next));

        let fit = ToolbarRect { left: vw - pad - fit_w, top, right: vw - pad, bottom };
        let zin = ToolbarRect { left: fit.left - pad - bw, top, right: fit.left - pad, bottom };
        let zout = ToolbarRect { left: zin.left - pad - bw, top, right: zin.left - pad, bottom };
        let label_right = if zout.left > next.right + pad * 2 {
            buttons.push((ToolbarButton::ZoomOut, zout));
            buttons.push((ToolbarButton::ZoomIn, zin));
            buttons.push((ToolbarButton::FitPage, fit));
            zout.left - pad
        } else {
            vw - pad
        };
        let label = (label_right > next.right + pad).then_some(ToolbarRect {
            left: next.right + pad,
            top,
            right: label_right,
            bottom,
        });
        (buttons, label)
    }

    pub fn toolbar_hit_test(&self, x: i32, y: i32) -> Option<ToolbarButton> {
        let (buttons, _) = self.toolbar_buttons();
        buttons.into_iter().find_map(|(b, r)| r.contains(x, y).then_some(b))
    }

    pub fn page_label(&self) -> String {
        if self.page_count == 0 {
            return String::new();
        }
        let pct = (self.effective_zoom() * 100.0).round() as u32;
        format!("{} / {}  ({pct}%)", self.current_page + 1, self.page_count)
    }

    /// Computes the active page's rendered dimensions and placement inside the client area.
    pub fn layout(&self) -> Option<PreviewLayout> {
        let doc = self.doc.as_ref()?;
        if self.viewport.0 == 0 || self.viewport.1 == 0 || self.page_count == 0 {
            return None;
        }
        let page_size = doc.page_size(self.current_page).ok()?;
        let th = self.toolbar_height();
        let content_w = self.viewport.0;
        let content_h = self.viewport.1.saturating_sub(th);
        if content_w == 0 || content_h == 0 {
            return None;
        }
        let margin = ((8 * self.dpi) / DEFAULT_DPI).min(content_w / 8).min(content_h / 8);
        let avail_w = content_w.saturating_sub(margin * 2).max(1);
        let avail_h = content_h.saturating_sub(margin * 2).max(1);

        let max_side = self.options.max_side.clamp(1, MAX_PREVIEW_SIDE);
        let max_pixels = self.options.max_pixels.clamp(1, MAX_PREVIEW_PIXELS);

        let (render_w, render_h, scale) = match self.zoom_mode {
            ZoomMode::FitPage => fit_within(page_size.w, page_size.h, avail_w.min(max_side), avail_h.min(max_side), max_pixels).ok()?,
            ZoomMode::FitWidth => fit_within(page_size.w, page_size.h, avail_w.min(max_side), max_side, max_pixels).ok()?,
            ZoomMode::Factor(factor) => {
                let desired_scale = (f64::from(self.dpi) / 72.0) * factor.clamp(MIN_ZOOM, MAX_ZOOM);
                let desired_w = (f64::from(page_size.w) * desired_scale).ceil().max(1.0).min(f64::from(max_side)) as u32;
                let desired_h = (f64::from(page_size.h) * desired_scale).ceil().max(1.0).min(f64::from(max_side)) as u32;
                fit_within(page_size.w, page_size.h, desired_w, desired_h, max_pixels).ok()?
            }
        };

        let padded_w = render_w.saturating_add(margin * 2);
        let padded_h = render_h.saturating_add(margin * 2);
        let max_scroll_x = padded_w.saturating_sub(content_w).min(i32::MAX as u32) as i32;
        let max_scroll_y = padded_h.saturating_sub(content_h).min(i32::MAX as u32) as i32;
        let sx = self.scroll_x.clamp(0, max_scroll_x);
        let sy = self.scroll_y.clamp(0, max_scroll_y);

        let dest_x = if render_w <= avail_w {
            ((content_w - render_w) / 2).min(i32::MAX as u32) as i32
        } else {
            (margin as i32).saturating_sub(sx)
        };
        let dest_y = (th as i32).saturating_add(if render_h <= avail_h {
            ((content_h - render_h) / 2).min(i32::MAX as u32) as i32
        } else {
            (margin as i32).saturating_sub(sy)
        });

        Some(PreviewLayout {
            toolbar_height: th,
            content_w,
            content_h,
            render_w,
            render_h,
            scale,
            dest_x,
            dest_y,
            max_scroll_x,
            max_scroll_y,
        })
    }

    fn clamp_scroll(&mut self) {
        if let Some(layout) = self.layout() {
            self.scroll_x = self.scroll_x.clamp(0, layout.max_scroll_x);
            self.scroll_y = self.scroll_y.clamp(0, layout.max_scroll_y);
        } else {
            self.scroll_x = 0;
            self.scroll_y = 0;
        }
    }

    /// Returns the currently cached bitmap without rendering, if it matches the current layout.
    pub fn cached_bitmap(&self) -> Option<&BgraBitmap> {
        let layout = self.layout()?;
        let c = self.cached.as_ref()?;
        (c.page == self.current_page && c.width == layout.render_w && c.height == layout.render_h).then_some(&*c.bitmap)
    }

    /// Renders (or returns from cache) the active page as a shared `Arc<BgraBitmap>` so the
    /// Windows `WM_PAINT` handler can drop its mutex before issuing GDI calls.
    pub fn render_current_shared(&mut self, cancel: &CancelToken) -> Result<Arc<BgraBitmap>, ShellError> {
        if self.doc.is_none() {
            return Err(match &self.status {
                PreviewStatus::Error(e) => e.clone(),
                _ => ShellError::NotInitialized,
            });
        }
        let layout = self
            .layout()
            .ok_or_else(|| ShellError::InvalidArgument("preview viewport is empty or page size is invalid".into()))?;
        if let Some(c) = &self.cached
            && c.page == self.current_page
            && c.width == layout.render_w
            && c.height == layout.render_h
        {
            return Ok(Arc::clone(&c.bitmap));
        }
        // Avoid re-blocking WM_PAINT for the full timeout on every repaint of a failing/slow page.
        if let Some(f) = &self.cached_failure
            && f.page == self.current_page
            && f.width == layout.render_w
            && f.height == layout.render_h
        {
            return Err(f.error.clone());
        }

        let page = self.current_page;
        let doc = self.doc.as_ref().unwrap();
        let mut req = RenderRequest::page_f64(page, layout.scale).region(PixelRect::new(0, 0, layout.render_w, layout.render_h));
        req.threads = 0;
        req.display_list = false;
        req.annotations = true;
        req.no_zoom = true;
        req.background = [255, 255, 255, 255];

        let result = run_with_deadline(self.options.timeout, cancel, |tok| Ok(doc.render(&req, tok)?))
            .and_then(|rendered| {
                let mut dib = rgba_to_bgra_premultiplied(rendered.width, rendered.height, &rendered.data)?;
                dib.truncated = rendered.truncated;
                Ok(dib)
            });
        match result {
            Ok(dib) => {
                let shared = Arc::new(dib);
                self.cached_failure = None;
                self.cached = Some(CachedPage {
                    page,
                    width: layout.render_w,
                    height: layout.render_h,
                    bitmap: Arc::clone(&shared),
                });
                Ok(shared)
            }
            Err(e) => {
                if !matches!(e, ShellError::Cancelled) {
                    self.cached_failure = Some(CachedFailure {
                        page,
                        width: layout.render_w,
                        height: layout.render_h,
                        error: e.clone(),
                    });
                }
                Err(e)
            }
        }
    }

    /// Renders (or returns from cache) the active page at the current layout's pixel size.
    pub fn render_current(&mut self, cancel: &CancelToken) -> Result<&BgraBitmap, ShellError> {
        let _ = self.render_current_shared(cancel)?;
        Ok(&self.cached.as_ref().unwrap().bitmap)
    }
}
