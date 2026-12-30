//! The signatures sheet: kept signatures to place or delete, and the new-signature form with
//! Draw, Type and Image modes and black or blue ink.

use super::sheets::{sheet_centered, sheet_width};
use super::*;
use crate::signature::{STROKE, ink_color};
use rune::LineCap;

fn fit_preview(p: &crate::signature::Preview, max: [f32; 2]) -> [f32; 2] {
    let k = (max[0] / p.w.max(1.)).min(max[1] / p.h.max(1.)).min(1.0);
    [(p.w * k).max(1.), (p.h * k).max(1.)]
}

impl<H: Host> Ui<'_, H> {
    pub(super) fn sign_sheet(&self, root: El) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.view_insets();
        let centered = sheet_centered(w, h);
        let width = sheet_width(w, h, s.view_insets());
        let x = left + (w - left - right - width) / 2.;
        let creating = s.sign.creating || s.sign.kept.is_empty();
        let title = if creating { t::mobile_sign_new() } else { t::mobile_signatures() };
        let max_height = (h - top - bottom - if centered { 48. } else { 12. }).max(1.);
        let height = if creating {
            (if s.sign.mode == 1 { 530.0_f32 } else { 472. }).min(max_height)
        } else {
            (176. + s.sign.kept.len() as f32 * 66.).min(max_height)
        };
        let y = (if centered { top + (h - top - bottom - height) / 2. } else { h - bottom - height }) + s.sheet_offset;
        let head = row()
            .w_full()
            .h(56.)
            .center_y()
            .child(text(title.to_owned()).font(TextStyle::new(18., 600.)).color(k.c.text_base).grow(1.).min_w(0.).truncate())
            .child(self.glyph(t::close(), &ic::CLOSE, MobileView::back).key("close-sheet"));
        // Drawing consumes drags on the pad. On a short phone put the controls
        // beside it, with their own scroll area, so Save never needs a drag on ink.
        let split = creating && width >= 560. && height < 460.;
        let mut body = col()
            .key(if creating { "signature-draft" } else { "signature-library" })
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .scroll_margin(16.0)
            .gap(if split { 4. } else { 10. });
        if creating {
            if !split {
                body = body.child(text(t::mobile_sign_new_about().to_owned()).font(k.ty.small.lh(18.)).color(k.c.text_muted).wrap().w_full().px(4.));
            }
            body = body.child(self.sign_modes());
            if s.sign.mode == 1 {
                body = body.child(self.sign_text_field());
            }
            if !split {
                body = body.child(self.sign_pad(width - 32.));
            }
            if s.sign.mode == 2 {
                body = body.child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(8.)
                        .child(text(t::mobile_image_note().to_owned()).font(k.ty.small.lh(18.)).color(k.c.text_muted).wrap().grow(1.).min_w(0.))
                        .child(
                            self.word(t::mobile_choose_image(), |s| s.signature_choose_image())
                                .key("sign-image")
                                .radius(12.)
                                .border(1., k.c.border_base),
                        ),
                );
            } else {
                let mut inks = row().key("sign-inks").w_full().center_y().gap(8.).role("radiogroup").label(t::mobile_sign_ink());
                inks = inks.child(text(t::mobile_sign_ink().to_owned()).font(k.ty.ui).color(k.c.text_muted));
                for i in 0..2 {
                    let name = if i == 0 { t::mobile_colour_black() } else { t::mobile_colour_blue() };
                    let on = s.sign.ink == i;
                    let mut b = self.button(name, move |s| s.signature_ink(i)).size(48., 48.).radius(24.).role("radio").checked(on);
                    if on {
                        b = b.border(2., k.c.border_focus);
                    }
                    b = b.child(self.swatch(ink_color(i), 24.));
                    inks = inks.child(b.key(format!("sign-ink-{i}")));
                }
                inks = inks.child(el().grow(1.));
                if s.sign.mode == 0 && s.sign.strokes.iter().any(|st| !st.is_empty()) {
                    inks = inks.child(self.word(t::clear(), MobileView::signature_clear).key("sign-clear"));
                }
                body = body.child(inks);
            }
            if let Some(e) = &s.sign.error {
                body = body.child(
                    row()
                        .key("sign-error")
                        .w_full()
                        .center_y()
                        .gap(8.)
                        .px(4.)
                        .child(icon(&ic::CIRCLE_EXCLAMATION, 18.).color(k.c.danger.fg))
                        .child(text(e.clone()).font(k.ty.ui).color(k.c.danger.fg).wrap_anywhere().grow(1.).min_w(0.)),
                );
            }
            body = body.child(self.primary(t::mobile_sign_save(), MobileView::save_signature).w_full().key("sign-save"));
        } else {
            for i in 0..s.sign.kept.len() {
                let name = t::mobile_signature_n(i + 1);
                let mut pick = self
                    .button(&name, move |s| s.signature_place_kept(i))
                    .key(format!("signature-{i}"))
                    .grow(1.)
                    .h(56.)
                    .radius(10.)
                    .fill(Color::WHITE)
                    .border(1., k.c.border_base)
                    .center();
                if let Some(p) = &s.sign.kept[i].preview {
                    let [pw, ph] = fit_preview(p, [220., 40.]);
                    pick = pick.child(el().size(pw, ph).pixels(&p.px));
                }
                body = body.child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(pick)
                        .child(self.glyph(t::mobile_sign_delete(), &ic::TRASH, move |s| s.signature_forget(i)).key(format!("sign-delete-{i}"))),
                );
            }
            body =
                body.child(text(t::mobile_kept_on_device().to_owned()).font(k.ty.small.lh(18.)).color(k.c.text_muted).wrap().w_full().px(4.).py(4.));
            body = body.child(
                self.button(t::mobile_new_signature(), |s| s.signature_new())
                    .key("sign-new")
                    .w_full()
                    .h(48.)
                    .radius(24.)
                    .border(1., k.c.border_base)
                    .child(
                        row()
                            .center_y()
                            .gap(6.)
                            .child(icon(&ic::PLUS, 18.).color(k.c.text_base))
                            .child(text(t::mobile_new_signature().to_owned()).font(k.ty.ui_medium).color(k.c.text_base)),
                    ),
            );
        }
        if split {
            let pad_width = (width - 44.) * 0.5;
            body = row().w_full().grow(1.).min_h(0.).center_y().gap(12.).child(self.sign_pad(pad_width)).child(body.w(pad_width).h_full());
        }
        let mut panel = col()
            .key("mobile-sheet")
            .absolute(x, y)
            .size(width, if centered { height } else { height + bottom + 16. })
            .radius(16.)
            .fill(k.c.bg_base)
            .px(16.);
        if centered {
            panel = panel.pb(12.);
        }
        panel = panel
            .role("dialog")
            .label(title.to_string())
            .dir(self.dir())
            .child(head)
            .child(body);
        if !creating {
            panel = panel.drag_threshold(8.).claims_drag_axis(false).on_drag(move |h: &mut H, d: &mut rune::Drag, _: &mut Tx| {
                let s = h.mobile();
                if d.phase == rune::Phase::Up {
                    if !d.cancelled && (d.dy > height * 0.3 || d.velocity[1] > 700.) {
                        s.back();
                    }
                    s.sheet_offset = 0.;
                } else {
                    s.sheet_offset = d.dy.max(0.);
                }
            });
        }
        panel = panel.modal(true, |h: &mut H| h.mobile().back());
        if !centered {
            panel = panel.child(el().h(bottom + 28.));
        }
        let scrim = el().absolute(0., 0.).size(w, h).fill(Color::BLACK.alpha(0.35)).a11y_hidden();
        root.child(scrim).child(panel)
    }

    fn sign_modes(&self) -> El {
        let s = self.s;
        let k = self.k;
        let mut seg = row()
            .key("sign-mode")
            .w_full()
            .h(56.)
            .padding(4.)
            .gap(4.)
            .radius(14.)
            .fill(k.c.layer_02)
            .role("radiogroup")
            .label(t::mobile_signature_from());
        for (i, label) in [t::mobile_sign_draw(), t::mobile_sign_type(), t::mobile_sign_image()].into_iter().enumerate() {
            let on = s.sign.mode == i;
            let mut b = self.button(label, move |s| s.signature_mode(i)).grow(1.).h(48.).radius(10.).role("radio").checked(on);
            if on {
                b = b.fill(k.c.bg_icon_button_contrast);
            }
            b = b.child(text(label.to_owned()).font(k.ty.ui_medium).color(if on { k.c.submit_fg } else { k.c.text_base }).truncate());
            seg = seg.child(b.key(format!("sign-mode-{i}")));
        }
        seg
    }

    pub(super) fn sign_text_field(&self) -> El {
        let s = self.s;
        let k = self.k;
        rune::text_input(&s.sign.text, k.ty.ui)
            .key("sign-text")
            .label(t::mobile_sign_name().to_string())
            .single_line()
            .placeholder(t::mobile_your_name().to_string(), k.c.text_faint)
            .h(48.)
            .py(13.)
            .px(14.)
            .w_full()
            .fill(k.c.layer_02)
            .radius(16.)
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            .on_edit(|h: &mut H| &mut h.mobile().sign.text)
            .on_input_change(|h: &mut H, _tx: &mut Tx| h.mobile().signature_text_changed())
    }

    fn sign_pad(&self, pw: f32) -> El {
        let s = self.s;
        let k = self.k;
        let pw = pw.max(1.);
        let ph = 160.;
        let mut paper = el().key("sign-pad").w(pw).h(ph).radius(8.).fill(Color::WHITE).border(1., k.c.border_base).clip_soft(8.);
        match s.sign.mode {
            0 => {
                let color = ink_color(s.sign.ink);
                let mut shape = rune::shape::Shape::new().line([24., 124.], [pw - 24., 124.], 1., LineCap::Butt, Color::BLACK.alpha(0.18));
                for st in &s.sign.strokes {
                    shape =
                        if st.len() == 1 { shape.line(st[0], st[0], STROKE, LineCap::Round, color) } else { shape.stroke(st.clone(), STROKE, color) };
                }
                paper = paper.child(rune::canvas(shape).absolute(0., 0.).size(pw, ph));
                if s.sign.strokes.iter().all(Vec::is_empty) {
                    paper = paper.child(text(t::mobile_sign_here().to_owned()).font(k.ty.small).color(Color::BLACK.alpha(0.4)).absolute(24., 130.));
                }
                paper
                    .on_touch(|h: &mut H, e: rune::TouchEvent, tx: &mut Tx| {
                        let p = [e.x.clamp(1., e.w.max(2.) - 1.), e.y.clamp(1., e.h.max(2.) - 1.)];
                        let phase = match e.phase {
                            TouchPhase::Started => Phase::Start,
                            TouchPhase::Moved => Phase::Move,
                            TouchPhase::Ended => Phase::End,
                            TouchPhase::Cancelled => Phase::Cancel,
                        };
                        tx.wake_after(std::time::Duration::from_millis(8));
                        h.mobile().signature_touch(e.id, phase, p);
                        true
                    })
                    .on_drag(|h: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
                        if d.touch {
                            return;
                        }
                        let p = [d.x.clamp(1., d.w.max(2.) - 1.), d.y.clamp(1., d.h.max(2.) - 1.)];
                        match d.phase {
                            rune::Phase::Down => h.mobile().draw_start(p),
                            rune::Phase::Move => h.mobile().draw_move(p),
                            rune::Phase::Up => h.mobile().draw_end(),
                        }
                        tx.wake_after(std::time::Duration::from_millis(8));
                    })
            }
            1 => {
                let mut fill = col().absolute(0., 0.).size(pw, ph).center();
                if let Some(p) = &s.sign.type_preview {
                    let [w, h] = fit_preview(p, [pw - 32., ph - 28.]);
                    fill = fill.child(el().size(w, h).pixels(&p.px));
                } else {
                    fill = fill.child(text(t::mobile_typed_empty().to_owned()).font(k.ty.small).color(Color::BLACK.alpha(0.4)));
                }
                paper.child(fill)
            }
            _ => {
                let mut fill = col().absolute(0., 0.).size(pw, ph).center();
                if let Some(p) = &s.sign.image_preview {
                    let [w, h] = fit_preview(p, [pw - 32., ph - 24.]);
                    fill = fill.child(el().size(w, h).pixels(&p.px));
                } else {
                    fill = fill.child(text(t::mobile_image_empty().to_owned()).font(k.ty.small).color(Color::BLACK.alpha(0.4)).wrap().px(16.));
                }
                paper.child(fill)
            }
        }
    }
}
