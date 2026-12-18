use super::*;
use reader_i18n::t;
use reader_view_core::icons;
use rune::{Icon, ScrollSpec, TextStyle, TouchPhase};
use std::marker::PhantomData;

mod reading;
mod sheets;
mod whats_new;

struct Ui<'a, H> {
    s: &'a MobileView,
    k: &'a Kit,
    host: PhantomData<H>,
}
impl MobileView {
    pub fn view(&self, k: &Kit) -> El {
        self.embedded::<Self>(k)
    }
    pub fn embedded<H: Host>(&self, k: &Kit) -> El {
        Ui::<H> { s: self, k, host: PhantomData }.root()
    }
}

impl<H: Host> Ui<'_, H> {
    fn button(&self, label: &str, action: impl Fn(&mut MobileView) + 'static) -> El {
        el().h(48.).min_w(48.).center().role("button").label(label.to_owned()).on_press(move |host: &mut H| action(host.mobile()))
    }
    fn glyph(&self, label: &str, glyph: &'static Icon, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action).w(48.).child(icon(glyph, 22.).color(self.k.c.icon_base))
    }
    fn word(&self, label: &str, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action).px(12.).child(text(label.to_owned()).font(self.k.ty.ui_medium).color(self.k.c.text_base).truncate())
    }
    fn primary(&self, label: &str, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action)
            .px(16.)
            .radius(24.)
            .fill(self.k.c.bg_icon_button_contrast)
            .child(text(label.to_owned()).font(self.k.ty.ui_medium).color(self.k.c.submit_fg))
    }
    fn root(&self) -> El {
        let s = self.s;
        let [w, h] = s.viewport;
        let mut root = el().key("mobile-view").w_full().h_full().clip_soft(0.).fill(self.k.c.bg_base).instant_entrances().on_layout_tx(
            |host: &mut H, r: [f32; 4], tx: &mut Tx| {
                let s = host.mobile();
                let size = [r[2], r[3]];
                if size != s.viewport || s.scale != tx.scale() {
                    s.resize(size, tx.scale());
                } else {
                    tx.live_only();
                }
            },
        );
        if let Some(doc) = &s.doc {
            root = root.child(if s.reading { self.read(doc) } else { self.canvas(doc) });
            if s.chrome && s.sheet != Some(Sheet::Find) {
                root = self.bars(root, doc.page_count());
            }
        } else {
            root = root.child(self.home());
        }
        if let Some(sheet) = s.sheet {
            root = self.sheet(root, sheet);
        }
        if let Some(msg) = s.error.as_ref().or(s.progress.as_ref()) {
            let width = (w - 32.).clamp(1., 560.);
            let mut pill = row()
                .absolute((w - width) / 2., (h - 158. - s.insets[2]).max(0.))
                .w(width)
                .min_h(56.)
                .center_y()
                .px(8.)
                .radius(28.)
                .fill(self.k.c.bg_base)
                .border(1., self.k.c.border_base)
                .role("alert");
            if s.error.is_some() {
                pill = pill.child(icon(&ic::CIRCLE_EXCLAMATION, 20.).color(self.k.c.danger.fg));
            }
            pill = pill.child(text(msg.clone()).font(self.k.ty.ui).color(self.k.c.text_base).wrap().grow(1.).min_w(0.).px(8.));
            if s.error.is_some() {
                pill = pill.child(self.glyph(t::close(), &ic::CLOSE, |s| s.error = None));
            }
            root = root.child(pill);
        }
        if s.whats_new.notice && s.sheet.is_none() {
            root = self.whats_new_toast(root);
        }
        if s.whats_new.open {
            root = self.whats_new_dialog(root);
        }
        root
    }
    fn home(&self) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.insets;
        let width = (w - left - right - 32.).clamp(1., 560.);
        let x = left + (w - left - right - width) / 2.;
        let header = row()
            .absolute(x, top + 4.)
            .size(width, 56.)
            .center_y()
            .child(text(s.brand.clone()).font(TextStyle::new(22., 600.)).color(k.c.text_base).grow(1.).truncate())
            .child(self.glyph("Privacy", &ic::LOCK, |s| s.show(Some(Sheet::Privacy))))
            .child(self.glyph(t::settings(), &ic::SETTINGS_GEAR, |s| s.show(Some(Sheet::Settings))))
            .child(self.glyph(t::mobile_more(), &ic::OUTLINE_DOTS, |s| s.show(Some(Sheet::More))).key("mobile-more"));
        let mut body = col()
            .key("mobile-home")
            .absolute(x, top + 64.)
            .size(width, (h - top - bottom - 64.).max(1.))
            .scroll(ScrollSpec::default())
            .center_y()
            .gap(8.);
        if s.recents.is_empty() {
            body = body
                .child(el().h(((h - top - bottom - 360.) * 0.41).max(0.)))
                .child(
                    el().size(64., 64.)
                        .center()
                        .radius(20.)
                        .fill(k.c.bg_accent.alpha(0.1))
                        .child(icon(&ic::FILE_DOCUMENT, 32.).color(k.c.icon_accent)),
                )
                .child(text(t::open_a_pdf()).font(TextStyle::new(24., 600.)).color(k.c.text_base))
                .child(text("Your files stay on this device.").font(k.ty.ui).color(k.c.text_muted))
                .child(el().h(12.));
        } else {
            body = body.child(text(t::recent()).font(k.ty.ui_medium).color(k.c.text_muted).w_full());
            for (i, (name, _)) in s.recents.iter().enumerate() {
                body = body.child(self.item(name, move |s| {
                    let (name, doc) = s.recents.remove(i);
                    if let Err(e) = s.open_document(name, doc) {
                        s.report(e);
                    }
                }));
            }
        }
        body = body
            .child(self.primary(t::gotor_confirm_open(), |s| s.request(Request::Open)).key("mobile-open").w(width.min(300.)))
            .child(self.word("Open from Google Drive", |s| s.request(Request::DriveOpen)).w(width.min(300.)));
        el().size(w, h).child(header).child(body)
    }
    fn canvas(&self, doc: &Document) -> El {
        let s = self.s;
        let [w, h] = s.viewport;
        let mut canvas = el()
            .key("mobile-canvas")
            .size(w, h)
            .fill(self.k.c.layer_02)
            .clip_soft(0.)
            .on_wheel(|host: &mut H, event: rune::WheelEvent, _: &mut Tx| {
                host.mobile().pan(-event.dx, -event.dy);
                true
            })
            .on_magnify(|host: &mut H, event: rune::MagnifyEvent, _: &mut Tx| {
                host.mobile().zoom_at(1. + event.delta, Point::new(event.x, event.y));
                true
            })
            .on_touch(|host: &mut H, e: rune::TouchEvent, tx: &mut Tx| {
                let phase = match e.phase {
                    TouchPhase::Started => Phase::Start,
                    TouchPhase::Moved => Phase::Move,
                    TouchPhase::Ended => Phase::End,
                    TouchPhase::Cancelled => Phase::Cancel,
                };
                host.mobile().touch(phase, e.id, Point::new(e.x, e.y), e.time);
                tx.wake_after(std::time::Duration::from_millis(8));
                true
            })
            .on_drag(|host: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
                if d.touch {
                    return;
                }
                let phase = match d.phase {
                    rune::Phase::Down => Phase::Start,
                    rune::Phase::Move => Phase::Move,
                    rune::Phase::Up if d.cancelled => Phase::Cancel,
                    rune::Phase::Up => Phase::End,
                };
                host.mobile().touch(phase, 0, Point::new(d.x, d.y), d.time);
                tx.wake_after(std::time::Duration::from_millis(8));
            });
        let selected = s.selected_rects();
        let z = s.zoom();
        let highlight = |r: Rect, color: Color| el().absolute(r.x0 * z, r.y0 * z).size(r.width() * z, r.height() * z).fill(color);
        for i in s.layout.range(s.scroll[1], s.scroll[1] + h) {
            let r = s.layout.page_rect(i);
            let mut page = s.paint.page(doc, &s.layout, i).absolute(r.x0 - s.scroll[0], r.y0 - s.scroll[1]);
            for (r, current) in s.hit_rects(i) {
                page = page.child(highlight(r, rune_theme_opencode::scale("amber", false, if current { 10 } else { 8 }).alpha(0.48)));
            }
            for (_, r) in selected.iter().filter(|(p, _)| *p == i) {
                page = page.child(highlight(*r, self.k.c.bg_accent.alpha(0.3)));
            }
            // The shared tiles omit /NoZoom annotations. Keep their markers readable at fit width.
            for note in doc.annots(i).iter().filter(|a| a.note() && a.reply_to.is_none()) {
                page = page.child(
                    el().absolute(note.rect[0] * z, note.rect[1] * z)
                        .size(20., 20.)
                        .radius(4.)
                        .center()
                        .fill(rune_theme_opencode::scale("amber", false, 9))
                        .child(icon(&ic::COMMENT, 16.).color(Color::BLACK)),
                );
            }
            if i == s.target.0 && s.stroke.len() > 1 {
                let points = s.stroke.iter().map(|p| [p.x * z, p.y * z]).collect::<Vec<_>>();
                let ink = if s.tool == Some(Tool::Signature) { rune_theme_opencode::scale("blue", false, 11) } else { Color::BLACK };
                let stroke = rune::shape::Shape::new().stroke(points, 2. * z, ink);
                page = page.child(rune::canvas(stroke).absolute(0., 0.).size(r.width(), r.height()));
            }
            canvas = canvas.child(page);
        }
        if let Some(points) = s.handle_points() {
            for p in points {
                canvas = canvas.child(el().absolute(p.x - 7., p.y - 7.).size(14., 14.).radius(7.).fill(self.k.c.bg_accent));
            }
        }
        canvas
    }
    fn bars(&self, mut root: El, n: usize) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.insets;
        let width = w - left - right;
        let mut bar = row()
            .absolute(left, top)
            .size(width, 56.)
            .fill(k.c.bg_base)
            .center_y()
            .child(self.glyph(t::back(), &ic::ARROW_LEFT, MobileView::back).key("mobile-back"))
            .child(text(s.name.clone()).font(k.ty.ui_medium).color(k.c.text_base).grow(1.).min_w(0.).truncate());
        if s.dirty() {
            bar = bar.child(el().size(6., 6.).radius(3.).fill(k.c.bg_accent));
        }
        if s.edit.as_ref().is_some_and(EditDoc::can_undo) {
            bar = bar.child(self.glyph(t::undo(), &icons::UNDO, MobileView::undo));
        }
        if s.edit.as_ref().is_some_and(EditDoc::can_redo) {
            bar = bar.child(self.glyph(t::redo(), &ic::OUTLINE_ROTATE_CLOCKWISE, MobileView::redo));
        }
        let wide = width >= 680.;
        if wide && !s.reading {
            bar = bar
                .child(self.glyph(t::pages(), &ic::FILE_TREE, |s| s.show(Some(Sheet::Pages))))
                .child(self.glyph(t::mobile_highlight(), &icons::HIGHLIGHT, |s| s.select_tool(Tool::Highlight)))
                .child(self.glyph(t::draw(), &icons::INK, |s| s.select_tool(Tool::Ink)))
                .child(self.glyph(t::sign(), &icons::SIGN, |s| s.select_tool(Tool::Signature)))
                .child(self.glyph(t::scope_tool(), &ic::PLUS, |s| s.show(Some(Sheet::Tools))));
        }
        if width >= 360. && !s.reading && s.selection.is_none() {
            bar = bar.child(self.glyph(t::reading_read(), &ic::OUTLINE_TEXT, |s| s.show(Some(Sheet::Read))));
        }
        if width >= 360. {
            bar = bar.child(self.glyph(t::save(), &ic::DOWNLOAD, |s| s.show(Some(Sheet::Save))));
        }
        bar = bar
            .child(self.glyph(t::find(), &ic::MAGNIFYING_GLASS, |s| s.show(Some(Sheet::Find))).key("mobile-find"))
            .child(self.glyph(t::mobile_contents(), &ic::BULLET_LIST, |s| s.show(Some(Sheet::Outline))))
            .child(self.glyph(t::mobile_more(), &ic::OUTLINE_DOTS, |s| s.show(Some(Sheet::More))).key("mobile-more"));
        root = root.child(bar);
        let pill = |y: f32, width: f32| {
            row()
                .absolute(left + (w - left - right - width) / 2., y)
                .size(width, 56.)
                .padding(4.)
                .radius(28.)
                .fill(k.c.bg_base)
                .border(1., k.c.border_base)
                .center_y()
        };
        if let Some([a, b]) = s.handle_points() {
            let y = if a.y > 124. { a.y - 64. } else { (b.y + 20.).min(h - 64. - bottom) };
            let mut actions = pill(y, width.min(320.)).key("selection-actions");
            for (name, glyph, tool) in [
                (t::copy(), &ic::COPY, None),
                (t::mobile_highlight(), &icons::HIGHLIGHT, Some(Tool::Highlight)),
                (t::mobile_underline(), &icons::UNDERLINE, Some(Tool::Underline)),
                (t::mobile_strike_through(), &icons::STRIKE, Some(Tool::Strikeout)),
                (t::markup_note(), &ic::COMMENT, Some(Tool::Note)),
                (t::mobile_edit_text(), &ic::PENCIL_LINE, Some(Tool::EditText)),
            ] {
                actions = actions.child(self.glyph(name, glyph, move |s| if let Some(t) = tool { s.select_tool(t) } else { s.copy() }).grow(1.));
            }
            return root.child(actions);
        }
        let y = h - bottom - 68.;
        if s.reading {
            return root.child(
                pill(y, width.min(334.))
                    .child(self.glyph(t::previous_page(), &ic::CHEVRON_LEFT, |s| s.goto(s.page().saturating_sub(1))))
                    .child(self.word("Aa", |s| s.show(Some(Sheet::Read))).grow(1.))
                    .child(self.glyph(t::next_page(), &ic::CHEVRON_RIGHT, |s| s.goto(s.page() + 1)))
                    .child(self.primary(t::done(), MobileView::back)),
            );
        }
        if let Some(t) = s.tool {
            return root.child(
                pill(y, width.min(360.))
                    .child(text(tool_name(t)).font(k.ty.ui_medium).color(k.c.text_base).grow(1.).px(16.))
                    .child(self.primary(t::done(), |s| s.tool = None)),
            );
        }
        let page = format!("{} / {n}", s.page() + 1);
        root = root.child(
            self.word(&page, |s| s.show(Some(Sheet::Pages)))
                .absolute(left + (width - 96.) / 2., if wide { y + 6. } else { y - 54. })
                .w(96.)
                .radius(24.)
                .fill(k.c.bg_base)
                .border(1., k.c.border_base),
        );
        if wide {
            return root;
        }
        let mut dock = pill(y, (width - 24.).min(528.)).key("mobile-dock");
        type DockAction = (&'static str, &'static Icon, fn(&mut MobileView));
        let actions: [DockAction; 5] = [
            (t::pages(), &ic::FILE_TREE, |s| s.show(Some(Sheet::Pages))),
            (t::mobile_highlight(), &icons::HIGHLIGHT, |s| s.select_tool(Tool::Highlight)),
            (t::draw(), &icons::INK, |s| s.select_tool(Tool::Ink)),
            (t::mobile_sign(), &icons::SIGN, |s| s.select_tool(Tool::Signature)),
            (t::scope_tool(), &ic::PLUS, |s| s.show(Some(Sheet::Tools))),
        ];
        let labels = actions.iter().all(|(name, _, _)| name.chars().count() as f32 * 7. < (width - 32.) / 5.);
        for (index, (name, glyph, action)) in actions.into_iter().enumerate() {
            let mut cell = col().center().gap(1.).child(icon(glyph, 20.).color(k.c.icon_base));
            if labels {
                cell = cell.child(text(name).font(k.ty.small).color(k.c.text_base));
            }
            dock = dock.child(self.button(name, action).key(format!("mobile-dock-{index}")).w(48.).grow(1.).child(cell));
        }
        root.child(dock)
    }
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Highlight => t::mobile_highlight(),
        Tool::Underline => t::mobile_underline(),
        Tool::Strikeout => t::mobile_strike_through(),
        Tool::Ink => t::draw(),
        Tool::Note => t::mobile_add_note(),
        Tool::AddText => t::text_box(),
        Tool::EditText => t::mobile_edit_text(),
        Tool::Signature => "Draw signature",
        Tool::Stamp => t::mobile_add_stamp(),
        Tool::Redact => t::markup_redact(),
    }
}
