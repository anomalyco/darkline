//! Inline form UI: a text field floats at its tap above the keyboard, and combo/list options open
//! next to their field.

use super::*;
use crate::forms::Choice;

impl<H: Host> Ui<'_, H> {
    pub(super) fn form_sheet(&self, root: El) -> El {
        let s = self.s;
        let [w, h] = s.viewport;
        let dismiss: fn(&mut MobileView) = if s.choice.is_some() { MobileView::back } else { MobileView::finish_form_input };
        let blocker = el().absolute(0., 0.).size(w, h).fill(Color::TRANSPARENT).on_background_press(move |h: &mut H| dismiss(h.mobile()));
        let card = if let Some(choice) = &s.choice {
            self.choice_card(choice)
        } else if let Some(at) = s.field_at {
            self.text_card(at)
        } else {
            return root;
        };
        root.child(blocker).child(card)
    }

    fn card_width(&self) -> f32 {
        let [w, _] = self.s.viewport;
        let [_, right, _, left] = self.s.insets;
        (w - left - right - 16.).clamp(1., 340.)
    }

    /// Where a card at page point `at` sits: beside the tap, clamped inside the safe area and
    /// above the keyboard.
    fn anchored(&self, at: (usize, Point), height: f32) -> (f32, f32) {
        let s = self.s;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.insets;
        let (ax, ay) = if !s.layout.is_empty() && at.0 < s.layout.len() {
            let p = s.layout.to_view(at.0, at.1);
            (p.x - s.scroll[0], p.y - s.scroll[1])
        } else {
            (left + (w - left - right) * 0.5, top + 80.)
        };
        let card_w = self.card_width();
        let x = (ax - card_w * 0.5).clamp(left + 8., (w - right - card_w - 8.).max(left + 8.));
        let min_y = top + 8.;
        let max_y = (h - bottom - height - 8.).max(min_y);
        let y = if ay + 12. <= max_y { (ay + 12.).max(min_y) } else { (ay - height - 12.).clamp(min_y, max_y) };
        (x, y)
    }

    fn text_card(&self, at: (usize, Point)) -> El {
        let s = self.s;
        let k = self.k;
        let input_h = if s.field_options.multiline { 96. } else { 48. };
        let card_h = 16. + input_h + 4. + 48.;
        let (x, y) = self.anchored(at, card_h);
        let label = if s.field_options.label.is_empty() { s.field.as_deref().unwrap_or("") } else { s.field_options.label.as_str() };
        let input = self.field(label);
        col()
            .key("mobile-sheet")
            .absolute(x, y)
            .w(self.card_width())
            .gap(4.)
            .px(8.)
            .py(8.)
            .radius(16.)
            .fill(k.c.bg_base)
            .border(1., k.c.border_base)
            .role("dialog")
            .label(label.to_string())
            .child(row().w_full().h(input_h).center_y().child(input))
            .child(row().w_full().h(48.).justify_end().child(self.primary(t::done(), MobileView::finish_form_input).key("form-done")))
    }

    fn choice_card(&self, choice: &Choice) -> El {
        let s = self.s;
        let k = self.k;
        let [_, h] = s.viewport;
        let [top, _, bottom, _] = s.insets;
        let done = choice.multi || choice.editable;
        let rows = choice.options.len();
        let height_with = |list: f32| {
            let mut total = 16. + 48.;
            let mut count = 1;
            if choice.editable {
                total += 48.;
                count += 1;
            }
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
        let available = (h - top - bottom - 16.).max(120.);
        let full = rows as f32 * 48.;
        let list_h = if rows == 0 {
            0.
        } else if height_with(full) <= available {
            full
        } else {
            (available - height_with(0.)).clamp(48., full)
        };
        let card_h = height_with(list_h);
        let (x, y) = self.anchored(choice.at, card_h);
        let mut card = col()
            .key("mobile-sheet")
            .absolute(x, y)
            .w(self.card_width())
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
        if choice.editable {
            card = card.child(row().w_full().child(self.field(&choice.label)));
        }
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
