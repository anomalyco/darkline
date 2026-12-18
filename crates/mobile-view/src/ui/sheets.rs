use super::*;
use crate::{export::Format, organize::Action};
use Sheet::*;

const PRIVACY: &str = "Files are opened and edited on this device. Only files you choose to share or send to Google Drive leave your browser. Recent files stay in memory until you close this tab.";

impl<H: Host> Ui<'_, H> {
    pub(super) fn item(&self, label: &str, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action).w_full().child(
            row()
                .w_full()
                .center_y()
                .px(8.)
                .child(text(label.to_owned()).font(self.k.ty.ui).color(self.k.c.text_base).truncate().min_w(0.).grow(1.))
                .child(icon(&ic::CHEVRON_RIGHT, 16.).color(self.k.c.icon_muted)),
        )
    }
    fn field(&self, label: &str) -> El {
        rune::text_input(&self.s.input, self.k.ty.ui)
            .key("mobile-input")
            .label(label.to_string())
            .single_line()
            .placeholder(label.to_string(), self.k.c.text_faint)
            .h(48.)
            .py(13.)
            .px(14.)
            .grow(1.)
            .min_w(0.)
            .fill(self.k.c.layer_02)
            .radius(16.)
            .color(self.k.c.text_base)
            .caret(self.k.c.text_base, self.k.selection())
            .on_edit(|h: &mut H| &mut h.mobile().input)
            .on_input_change(|h: &mut H, _tx: &mut Tx| {
                let s = h.mobile();
                if s.sheet == Some(Find) {
                    s.find(&s.input.text.clone());
                }
            })
    }
    pub(super) fn sheet(&self, root: El, sheet: Sheet) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.insets;
        let width = (w - left - right).clamp(1., 640.);
        let x = left + (w - left - right - width) / 2.;
        if sheet == Find {
            return root
                .child(row().absolute(x, top).size(width, 64.).padding(8.).fill(k.c.bg_base).child(self.field(t::find())).child(self.glyph(
                    t::close(),
                    &ic::CLOSE,
                    MobileView::back,
                )))
                .child(
                    row()
                        .absolute(x, h - bottom - 64.)
                        .size(width, 64.)
                        .center_y()
                        .px(16.)
                        .fill(k.c.bg_base)
                        .child(text(s.search.count()).font(k.ty.ui).color(k.c.text_base).grow(1.))
                        .child(self.glyph(t::previous_match(), &ic::CHEVRON_LEFT, |s| s.step_hit(false)))
                        .child(self.glyph(t::next_match(), &ic::CHEVRON_RIGHT, |s| s.step_hit(true))),
                );
        }
        let title = match sheet {
            Pages => t::pages(),
            Outline => t::mobile_contents(),
            Bookmarks => t::menu_bookmarks(),
            Read => t::reading_mode(),
            Tools => "Markup and edit",
            More => if s.doc.is_some() { t::more_document() } else { t::mobile_more() },
            Save => "Save a copy",
            Settings => t::settings(),
            Arrange => "Arrange pages",
            Layers => t::layers(),
            Export => t::export(),
            Ocr => t::ocr_web_find(),
            Note => t::mobile_note(),
            ConfirmRedaction => t::redact_apply(),
            Input => s.field.as_deref().unwrap_or_else(|| s.tool.map_or("Edit", tool_name)),
            Close => "Save changes before closing?",
            Privacy => "Privacy",
            Find => unreachable!(),
        };
        let mut items = Vec::new();
        let info = |label: &str| text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted).wrap().w_full().px(8.).py(12.);
        let link = |label: &str, sheet| self.item(label, move |s| s.show(Some(sheet)));
        match sheet {
            Pages => items.push(self.grid(width - 32.)),
            Outline => {
                items.push(link(t::menu_bookmarks(), Bookmarks));
                let outline = s.outline();
                if outline.is_empty() {
                    items.push(info("This document has no outline."));
                }
                for (title, page) in outline {
                    items.push(self.item(&title, move |s| {
                        s.goto(page);
                        s.show(None);
                    }));
                }
            }
            Bookmarks => {
                let page = s.page();
                let outline = s.outline();
                let present = outline.iter().any(|(name, index)| *index == page && *name == t::mobile_page(page + 1));
                items.push(self.item(if present { t::delete_bookmark() } else { t::add_bookmark() }, move |s| {
                    if let Err(e) = s.bookmark(page) {
                        s.report(e);
                    }
                }));
                for (name, page) in outline {
                    items.push(self.item(&name, move |s| {
                        s.goto(page);
                        s.show(None);
                    }));
                }
            }
            Read => {
                let choice = |label: &str, selected: bool, action: fn(&mut MobileView)| {
                    if selected { self.primary(label, action).grow(1.) } else { self.word(label, action).grow(1.) }
                };
                items.push(row().w_full().child(choice(t::mobile_serif(), s.serif, |s| s.serif = true)).child(choice(
                    t::mobile_sans(),
                    !s.serif,
                    |s| s.serif = false,
                )));
                items.push(
                    row()
                        .w_full()
                        .center_y()
                        .child(self.glyph(t::reading_smaller(), &ic::MINUS, |s| s.font_size = (s.font_size - 2.).max(13.)))
                        .child(text(format!("{} pt", s.font_size)).font(k.ty.ui).color(k.c.text_base).align(rune::Align::Center).grow(1.))
                        .child(self.glyph("Larger", &ic::PLUS, |s| s.font_size = (s.font_size + 2.).min(39.))),
                );
                items.push(
                    row()
                        .w_full()
                        .child(choice(t::mobile_appearance_light(), s.paper == 0, |s| s.paper = 0))
                        .child(choice(t::mobile_sepia(), s.paper == 1, |s| s.paper = 1))
                        .child(choice(t::mobile_appearance_dark(), s.paper == 2, |s| s.paper = 2)),
                );
                items.push(self.item("Return to PDF", |s| {
                    s.show(None);
                    s.back();
                }));
            }
            Tools => {
                for tool in [
                    Tool::Highlight,
                    Tool::Underline,
                    Tool::Strikeout,
                    Tool::Ink,
                    Tool::Note,
                    Tool::AddText,
                    Tool::EditText,
                    Tool::Signature,
                    Tool::Stamp,
                    Tool::Redact,
                ] {
                    items.push(self.item(tool_name(tool), move |s| s.select_tool(tool)));
                }
            }
            More => {
                if s.doc.is_some() {
                    for (name, sheet) in [
                        (t::reading_mode(), Read),
                        (t::save(), Save),
                        (t::scope_tool(), Tools),
                        ("Arrange pages", Arrange),
                        (t::menu_bookmarks(), Bookmarks),
                        (t::layers(), Layers),
                        ("Export or reduce file size", Export),
                        (t::ocr_web_find(), Ocr),
                    ] {
                        items.push(link(name, sheet));
                    }
                }
                items.push(self.item(&t::whats_new_in(reader_view_core::releases::current().version), |s| {
                    s.show(None);
                    s.whats_new.show();
                }).key("whats-new"));
                items.push(link(t::settings(), Settings));
            }
            Settings => {
                items.push(self.item(if s.dark { "Use light appearance" } else { "Use dark appearance" }, |s| s.dark = !s.dark));
                items.push(link("Privacy", Privacy));
                if !s.recents.is_empty() {
                    items.push(self.item("Clear recent files", |s| s.recents.clear()));
                }
            }
            Privacy => items.push(info(PRIVACY)),
            Arrange => {
                for (label, action) in [
                    (t::rotate_right(), Action::Rotate),
                    ("Move earlier", Action::Earlier),
                    ("Move later", Action::Later),
                    (t::pages_duplicate(), Action::Duplicate),
                    (t::mobile_insert_blank_page(), Action::Insert),
                    (t::mobile_delete_page(), Action::Delete),
                ] {
                    items.push(self.item(label, move |s| match s.organize(action) {
                        Ok(()) => s.show(None),
                        Err(e) => s.report(e),
                    }));
                }
            }
            Layers => {
                let layers = s.layer_rows();
                if layers.is_empty() {
                    items.push(info("This document has no layers."));
                }
                for (i, (name, on, _)) in layers.into_iter().enumerate() {
                    items.push(self.item(&format!("{} {name}", if on { "Hide" } else { "Show" }), move |s| s.toggle_layer(i)));
                }
            }
            Export => {
                for (label, format) in [
                    ("Plain text", Format::Text),
                    ("Markdown", Format::Markdown),
                    ("Word", Format::Word),
                    ("Excel", Format::Excel),
                    (t::reduce_title(), Format::Reduce),
                ] {
                    items.push(self.item(label, move |s| {
                        if s.export(format).is_ok() {
                            s.show(None);
                        }
                    }));
                }
            }
            Ocr => {
                items.push(info("Download recognition models if needed and recognize scanned pages on this device."));
                items.push(self.primary(t::ocr_web_find(), |s| {
                    if let Some(d) = s.doc.clone() {
                        s.request(Request::Ocr(d));
                    }
                    s.show(None);
                }));
            }
            Note => items.push(info(&s.input.text)),
            ConfirmRedaction => {
                items.push(info(t::redact_about()));
                items.push(info("Matching text in document properties, bookmarks and annotations is removed too."));
                items.push(
                    self.button(t::redact_apply(), |s| match s.mark(Tool::Redact) {
                        Ok(()) => {
                            s.tool = None;
                            s.show(None);
                            s.error = None;
                        }
                        Err(e) => s.report(e),
                    })
                    .child(text(t::redact_apply()).font(k.ty.ui_medium).color(k.c.danger.fg)),
                );
            }
            Input => {
                items.push(row().w_full().child(self.field(title)));
                items.push(self.primary(t::done(), |s| {
                    let result = if s.field.is_some() {
                        s.submit_field()
                    } else if let Some(t) = s.tool {
                        s.place_text(t, &s.input.text.clone())
                    } else {
                        Ok(())
                    };
                    match result {
                        Ok(()) => {
                            s.show(None);
                            s.tool = None;
                            s.error = None;
                        }
                        Err(e) => s.report(e),
                    }
                }));
            }
            Close => {
                items.push(link("Save a copy", Save));
                items.push(self.item(t::discard_changes(), MobileView::close));
            }
            Save => {
                for (label, request) in [
                    (t::save_as(), Request::Save as fn(String, Vec<u8>) -> Request),
                    (t::ocr_models_download(), Request::Download),
                    (t::mobile_share(), Request::Share),
                    ("Save to Google Drive", Request::DriveSave),
                ] {
                    items.push(self.item(label, move |s| match s.save_bytes() {
                        Ok(bytes) => {
                            let name = if s.name.to_ascii_lowercase().ends_with(".pdf") { s.name.clone() } else { format!("{}.pdf", s.name) };
                            s.request(request(name, bytes));
                            s.show(None);
                        }
                        Err(e) => s.report(e),
                    }));
                }
            }
            Find => unreachable!(),
        }
        let height = match sheet {
            Pages => 430.,
            Note | ConfirmRedaction => 370.,
            Read => 290.,
            _ => 84. + items.len() as f32 * 52. + if matches!(sheet, Privacy | Ocr) { 90. } else { 0. },
        };
        let height = height.min((h - top - bottom - 12.).max(1.));
        let head = row()
            .w_full()
            .h(56.)
            .center_y()
            .child(text(title.to_owned()).font(TextStyle::new(18., 600.)).color(k.c.text_base).grow(1.).min_w(0.).truncate())
            .child(self.glyph(t::close(), &ic::CLOSE, MobileView::back).key("close-sheet"))
            .touch_drags_at_once()
            .on_drag(move |h: &mut H, d: &mut rune::Drag, _: &mut Tx| {
                let s = h.mobile();
                s.sheet_offset = d.dy.max(0.);
                if d.phase == rune::Phase::Up {
                    if !d.cancelled && (d.dy > height * 0.3 || d.velocity[1] > 700.) {
                        s.back();
                    }
                    s.sheet_offset = 0.;
                }
            });
        let mut body = col().key(format!("sheet-{sheet:?}")).w_full().grow(1.).min_h(0.).scroll(ScrollSpec::default()).gap(4.);
        for item in items {
            body = body.child(item);
        }
        let panel = col()
            .key("mobile-sheet")
            .absolute(x, h - bottom - height + s.sheet_offset)
            .size(width, height + bottom + 16.)
            .radius(16.)
            .fill(k.c.bg_base)
            .px(16.)
            .role("dialog")
            .label(title.to_string())
            .child(head)
            .child(body)
            .child(el().h(bottom + 28.));
        root.child(el().absolute(0., 0.).size(w, h).fill(Color::BLACK.alpha(0.35)).on_press(|h: &mut H| h.mobile().back())).child(panel)
    }

    fn grid(&self, width: f32) -> El {
        let s = self.s;
        let k = self.k;
        let mut grid = col().w_full().gap(8.);
        let n = s.layout.len();
        let cell = ((width - 16.) / 3.).max(1.);
        for start in (s.grid..(s.grid + 6).min(n)).step_by(3) {
            let mut line = row().w_full().gap(8.);
            for i in start..(start + 3).min(n) {
                let size = s.layout.sizes[i];
                let scale = ((cell - 8.) / size.w).min(106. / size.h);
                let mut paper = el().size(size.w * scale, size.h * scale).fill(Color::WHITE);
                if let Some((_, px)) = s.thumbs.iter().find(|(p, _)| *p == i) {
                    paper = paper.pixels(px);
                }
                let page = self
                    .button(&format!("Page {}", i + 1), move |s| {
                        s.goto(i);
                        s.show(None);
                    })
                    .size(cell, 138.)
                    .fill(k.c.layer_02)
                    .radius(8.)
                    .border(1., if i == s.page() { k.c.border_focus } else { k.c.border_base })
                    .child(col().center().gap(4.).child(paper).child(text((i + 1).to_string()).font(k.ty.small).color(k.c.text_base)));
                line = line.child(page);
            }
            grid = grid.child(line);
        }
        let mut steps = row().w_full();
        if s.grid > 0 {
            steps = steps.child(self.word("Previous", |s| {
                s.grid = s.grid.saturating_sub(6);
                s.thumbs.clear();
            }));
        }
        if s.grid + 6 < n {
            steps = steps.child(el().grow(1.)).child(self.word("Next", |s| {
                s.grid += 6;
                s.thumbs.clear();
            }));
        }
        grid.child(steps)
    }
}

impl MobileView {
    pub(crate) fn thumbnail_tick(&mut self) -> bool {
        if self.sheet != Some(Pages) {
            return false;
        }
        let Some(doc) = &self.doc else {
            return false;
        };
        let i = self.grid + self.thumbs.len();
        if self.thumbs.len() == 6 || i >= doc.page_count() {
            return false;
        }
        let size = self.layout.sizes[i];
        let req = reader_core::RenderRequest::page(i, 256. / size.w.max(size.h).max(1.));
        let px = rune::Pixels::new();
        if let Ok(b) = doc.render(&req, &reader_core::CancelToken::new()) {
            px.set(b.width, b.height, b.data);
        }
        self.thumbs.push((i, px));
        true
    }
}
