//! The PDF widget is the editor. Only a choice field's list opens beside it.
use super::*;
use crate::forms::{Choice, TextOptions};

impl<H: Host> Ui<'_, H> {
    fn field_style(&self, options: &TextOptions) -> TextStyle {
        TextStyle { size: options.size * self.s.zoom(), line_height: 0., ..self.k.ty.ui }
    }

    pub(super) fn inline_form(&self, mut root: El, r: Rect) -> El {
        let s = self.s;
        let options = &s.field_options;
        if let Some(choice) = &s.choice {
            let [w, h] = s.viewport;
            let blocker = el().absolute(0., 0.).size(w, h).on_background_press(|host: &mut H| host.mobile().back());
            root = root.child(blocker).child(self.choice_card(choice, r));
            if !choice.editable {
                return root.child(el().absolute(r.x0, r.y0).size(r.width(), r.height()).border(1., self.k.c.bg_accent));
            }
        }
        let paper = kit(s.dark_pages());
        let mut input = rune::text_input(&s.input, self.field_style(options))
            .key("mobile-input")
            .label(options.label.clone())
            .px(2. * s.zoom())
            .py(2. * s.zoom())
            .fill(self.paper())
            .border(1., paper.c.bg_accent)
            .color(kit(self.s.dark_pages()).c.text_base)
            .caret(paper.c.text_base, paper.selection())
            .on_edit(|host: &mut H| &mut host.mobile().input);
        if options.password {
            input = input.secure();
        }
        if let Some(n) = options.max_len.filter(|n| *n > 0) {
            input = input.max_len(n);
        }
        if options.multiline {
            input = input.on_submit(|host: &mut H, _: &mut Tx| host.mobile().input.insert("\n"));
        } else {
            input = input.single_line().align_y(rune::Align::Center).on_submit(|host: &mut H, _: &mut Tx| host.mobile().finish_form_input());
        }
        if s.layout.rotation.is_zero() {
            root.child(input.absolute(r.x0, r.y0).size(r.width(), r.height()))
        } else {
            let z = s.zoom();
            let raw = s.field_at.and_then(|(page, _)| s.layout.sizes.get(page).copied()).unwrap_or_default();
            let (raw_w, raw_h) = (raw.w * z, raw.h * z);
            let turn = s.layout.rotation.turned_el("mobile-input-turn", raw_w, raw_h).child(input.absolute(0., 0.).size(raw_w, raw_h));
            root.child(el().absolute(r.x0, r.y0).size(r.width(), r.height()).child(turn))
        }
    }

    /// Keep the typed value over the old appearance until the edited page swaps.
    pub(super) fn committed(&self, mut page: El, i: usize, z: f32) -> El {
        if let Some(((p, r), options, value)) = &self.s.committed_field
            && *p == i
        {
            let words = text(value.clone()).font(self.field_style(options)).color(kit(self.s.dark_pages()).c.text_base);
            let mut field =
                el().absolute(r.x0 * z, r.y0 * z).size(r.width() * z, r.height() * z).fill(self.paper()).clip_soft(0.).px(2. * z).py(2. * z);
            if options.multiline {
                field = field.child(words.wrap_anywhere());
            } else {
                field = field.center_y().child(words);
            }
            page = page.child(field);
        }
        page
    }

    fn choice_card(&self, choice: &Choice, r: Rect) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.view_insets();
        let done = choice.multi || choice.editable;
        let rows = choice.options.len();
        let height_with = |list: f32| {
            let mut total = 16. + 48.;
            let mut count = 1;
            if rows > 0 {
                total += list;
                count += 1;
            }
            if done {
                total += 48.;
                count += 1;
            }
            total + 4. * (count - 1) as f32
        };
        let above = r.y0 - top - 12.;
        let below = h - bottom - r.y1 - 12.;
        let available = above.max(below).max(120.);
        let full = rows as f32 * 48.;
        let list_h = if rows == 0 {
            0.
        } else if height_with(full) <= available {
            full
        } else {
            (available - height_with(0.)).clamp(48., full)
        };
        let card_h = height_with(list_h);
        let width = (w - left - right - 16.).clamp(1., 340.);
        let x = r.x0.clamp(left + 8., (w - right - width - 8.).max(left + 8.));
        let y = if below >= card_h || below >= above { r.y1 + 4. } else { r.y0 - card_h - 4. };
        let mut card = col()
            .key("mobile-sheet")
            .absolute(x, y)
            .w(width)
            .gap(4.)
            .px(8.)
            .py(8.)
            .radius(16.)
            .fill(k.c.bg_base)
            .border(1., k.c.border_base)
            .role("dialog")
            .label(choice.label.clone())
            .child(
                row()
                    .w_full()
                    .h(48.)
                    .center_y()
                    .child(text(choice.label.clone()).font(k.ty.ui_medium).color(k.c.text_base).grow(1.).min_w(0.).truncate())
                    .child(self.glyph(t::close(), &ic::CLOSE, MobileView::back)),
            );
        if rows > 0 {
            let mut list = col().key("form-options").w_full().h(list_h).scroll(ScrollSpec::default());
            for (i, (export, shown)) in choice.options.iter().enumerate() {
                let label = if shown.trim().is_empty() { export.clone() } else { shown.clone() };
                let on = choice.selected.iter().any(|x| x == export);
                let mark = el()
                    .size(20., 20.)
                    .radius(if choice.multi { 4. } else { 10. })
                    .border(1.5, if on { k.c.bg_accent } else { k.c.border_base })
                    .fill(if on { k.c.bg_accent } else { Color::TRANSPARENT })
                    .center()
                    .child(if on { icon(&ic::CHECK_SMALL, 14.).color(k.c.submit_fg) } else { el().size(1., 1.) });
                let option = self
                    .button(&label, move |s| s.choose_option(i))
                    .key(format!("form-option-{i}"))
                    .w_full()
                    .h(48.)
                    .px(8.)
                    .role(if choice.multi { "checkbox" } else { "radio" })
                    .checked(on)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(8.)
                            .child(text(label).font(k.ty.ui).color(k.c.text_base).grow(1.).min_w(0.).truncate())
                            .child(mark),
                    );
                list = list.child(option);
            }
            card = card.child(list);
        }
        if done {
            card =
                card.child(row().w_full().h(48.).justify_end().child(self.primary(t::done(), MobileView::finish_form_input).key("form-choice-done")));
        }
        card
    }
}
