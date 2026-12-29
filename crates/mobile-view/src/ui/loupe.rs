use super::*;

impl<H: Host> Ui<'_, H> {
    pub(super) fn loupe(&self) -> Option<El> {
        let s = self.s;
        let finger = s.gesture.lens()?;
        let selection = s.selection?;
        let start = s.gesture.moving_start(selection);
        let (page, rect) = if let Some(edge) = if start { s.first_rect() } else { s.last_rect() } {
            edge
        } else {
            // Even when the handles cross and the selection collapses to a caret.
            let pos = selection.focus;
            let text = s.doc.as_ref()?.text_page(pos.page).ok()?;
            let ch = text.chars.get(pos.index).or_else(|| text.chars.last())?;
            let mut r = ch.quad.bbox();
            let x = if pos.index == text.chars.len() { r.x1 } else { r.x0 };
            r.x0 = x;
            r.x1 = x;
            (pos.page, r)
        };
        let edge = if start { rect.x0 } else { rect.x1 };
        let [vw, vh] = s.viewport;
        let [top, right, bottom, left] = s.view_insets();
        let w = (vw - left - right - 12.).min(128.);
        let h = (vh - top - bottom - 12.).min(64.);
        if w <= 0. || h <= 0. {
            return None;
        }
        let x = (finger.x - w * 0.5).clamp(left + 6., (vw - right - w - 6.).max(left + 6.));
        let above = finger.y - 74. - h * 0.5;
        let y = if above >= top + 6. { above } else { finger.y + 74. - h * 0.5 };
        let y = y.clamp(top + 6., (vh - bottom - h - 6.).max(top + 6.));

        // Reuse the very same Pixels handles as the page, including during an edit.
        // Only their transform and clip differ; no readback, raster or texture upload.
        let z = s.zoom() * 1.9;
        let accent = kit(s.dark_pages()).c.bg_accent;
        let raw = s.layout.sizes[page];
        let rotation = s.layout.rotation;
        let mut content = s.paint.page(&s.layout, page, z, s.page_theme()).key("loupe-inner");
        for r in s.selected_rects_on_page(page) {
            content = content.child(el().absolute(r.x0 * z, r.y0 * z).size(r.width() * z, r.height() * z).fill(accent.alpha(if s.dark_pages() { 0.18 } else { 0.3 })));
        }
        let anchor = rotation.to_display(Point::new(edge, rect.center().y), raw);
        let crop = if rotation.is_zero() {
            content.key("loupe-source").absolute(w * 0.5 - edge * z, h * 0.5 - rect.center().y * z)
        } else {
            let display = rotation.size(raw);
            el().key("loupe-source")
                .absolute(w * 0.5 - anchor.x * z, h * 0.5 - anchor.y * z)
                .size(display.w * z, display.h * z)
                .child(rotation.turned_el("loupe-turned", raw.w * z, raw.h * z).child(content.absolute(0., 0.)))
        };
        let stem = rect.height() * z;
        let edge_line = if rotation.swaps_axes() {
            el().key("loupe-edge").absolute((w - stem) * 0.5, h * 0.5 - 1.).size(stem, 2.).fill(accent)
        } else {
            el().key("loupe-edge").absolute(w * 0.5 - 1., (h - stem) * 0.5).size(2., stem).fill(accent)
        };
        let radius = h * 0.5;
        let ring = if s.dark_pages() { Color::WHITE.alpha(0.45) } else { Color::BLACK.alpha(0.28) };
        Some(
            el().key("selection-loupe")
                .absolute(x, y)
                .size(w, h)
                .radius(radius)
                .fill(self.paper())
                .shadow(3., 10., Color::BLACK.alpha(0.22))
                .child(
                    el().absolute(0., 0.)
                        .size(w, h)
                        .clip_soft(radius)
                        .child(crop)
                        .child(edge_line),
                )
                .child(el().absolute(0., 0.).size(w, h).radius(radius).border(1.25, ring)),
        )
    }
}
