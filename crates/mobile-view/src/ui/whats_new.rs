use super::*;
use reader_view_core::releases;
use rune::time::Instant;
use rune::{LineCap, ScrollSpec, Shape, Tween, canvas};
use std::time::Duration;

/// How long the post-update toast stays unless hovered, matching desktop and Web (#765 / #848).
const SHOWN: Duration = Duration::from_secs(6);
const TOAST_RADIUS: f32 = 28.;

/// Countdown for the post-update toast (DESIGN.md: thin line along its foot draining linearly;
/// hover pauses it). Uses `rune::time::Instant` so `wasm32` and native behave identically.
pub(crate) struct ToastTimer {
    pub(crate) until: Option<Instant>,
    life: Duration,
    left: Duration,
    line: Tween<[f32; 2]>,
}

impl ToastTimer {
    fn new(life: Duration, now: Instant) -> Self {
        Self::run(life, life, now)
    }

    fn run(life: Duration, left: Duration, now: Instant) -> Self {
        let share = left.as_secs_f32() / life.as_secs_f32();
        Self { until: Some(now + left), life, left, line: Tween::linear([0., share], [0., 0.], left) }
    }

    fn hover(&mut self, over: bool, tx: &mut Tx) {
        let now = Instant::now();
        if over {
            if let Some(until) = self.until.take() {
                self.left = until.saturating_duration_since(now);
                let share = self.left.as_secs_f32() / self.life.as_secs_f32();
                self.line = Tween::linear([0., share], [0., share], Duration::ZERO);
            }
        } else if self.until.is_none() {
            *self = Self::run(self.life, self.left, now);
            tx.wake_after(self.left);
        }
    }

    fn line(&self, key: &str, w: f32, radius: f32, k: &Kit) -> El {
        let ends = if reader_i18n::Language::current().rtl() { [w, 0.] } else { [0., w] };
        let shape = Shape::new().stroke_with(vec![[ends[0], 1.], [ends[1], 1.]], false, 2., LineCap::Butt, k.c.bg_accent);
        el()
            .key(key)
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .clip_rounded(radius)
            .child(canvas(shape).size(w, 2.).pin(Some(0.), None, None, Some(0.)).live_trim(&self.line))
    }
}

impl MobileView {
    pub(crate) fn open_whats_new(&mut self) {
        self.whats_new.show();
        self.whats_new_timer = None;
    }

    pub(crate) fn dismiss_whats_new_notice(&mut self) {
        self.whats_new.notice = false;
        self.whats_new_timer = None;
    }

    pub(crate) fn dismiss_whats_new(&mut self) {
        self.whats_new.open = false;
        self.sheet_offset = 0.;
    }

    /// Advance the post-update toast's 6 s countdown. Dropped while a sheet or the dialog hides
    /// the toast so it neither expires unseen nor returns stuck paused from a prior hover.
    pub(crate) fn tick_whats_new_at(&mut self, now: Instant) -> (bool, Option<Duration>) {
        if !self.whats_new.notice || self.whats_new.open || self.sheet.is_some() {
            self.whats_new_timer = None;
            return (false, None);
        }
        let Some(timer) = &self.whats_new_timer else {
            self.whats_new_timer = Some(ToastTimer::new(SHOWN, now));
            return (true, Some(SHOWN));
        };
        let Some(until) = timer.until else {
            return (false, None);
        };
        if now >= until {
            self.dismiss_whats_new_notice();
            return (true, None);
        }
        (false, Some(until - now))
    }
}

impl<H: Host> Ui<'_, H> {
    pub(super) fn whats_new_dialog(&self, root: El) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.view_insets();
        let centered = sheets::sheet_centered(w,h);
        let width = sheets::sheet_width(w,h,s.view_insets());
        let x = left + (w - left - right - width) / 2.;
        let height = (h - top - bottom - 12.).clamp(1., 610.);
        let news = &s.whats_new;
        let releases = news.releases();
        let multiple = releases.len() > 1;
        let head = row()
            .w_full()
            .min_h(56.)
            .center_y()
            .gap(8.)
            .child(
                row()
                    .grow(1.)
                    .min_w(0.)
                    .center_y()
                    .gap(8.)
                    .flex_wrap()
                    .py(8.)
                    .child(text(t::whats_new().to_owned()).font(TextStyle::new(18., 600.)).color(k.c.text_base).wrap_anywhere().role("heading").level(1))
                    .child(
                        el()
                            .shrink()
                            .h(22.)
                            .px(8.)
                            .radius(11.)
                            .center()
                            .fill(k.c.bg_accent.alpha(0.14))
                            .child(text(news.badge()).font(TextStyle::new(12., 600.)).color(k.c.text_accent)),
                    ),
            )
            .child(self.glyph(t::close(), &ic::CLOSE, MobileView::dismiss_whats_new).key("close-whats-new").focusable(true).press_on_return())
            .touch_drags_at_once()
            .on_drag(move |h: &mut H, d: &mut rune::Drag, _: &mut Tx| {
                let s = h.mobile();
                s.sheet_offset = d.dy.max(0.);
                if d.phase == rune::Phase::Up {
                    if !d.cancelled && (d.dy > height * 0.3 || d.velocity[1] > 700.) {
                        s.dismiss_whats_new();
                    } else {
                        s.sheet_offset = 0.;
                    }
                }
            });
        let mut body = col()
            .key("whats-new-body")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .key_scroll(rune::KeyScroll::new().page_overlap(44.0))
            .scroll_edge_fade(16.0)
            .scroll_margin(16.0)
            .focusable(true)
            .autofocus()
            .role("document")
            .label(t::whats_new())
            .gap(22.)
            .pt(8.)
            .pb(12.)
            .child(text(t::web_release_scope()).font(k.ty.ui).color(k.c.text_muted).wrap().w_full());
        for release in releases {
            let version = release.version;
            let mut notes = col().key(format!("whats-new-release-{version}")).dir(rune::Direction::Ltr).w_full().gap(14.);
            if multiple {
                notes = notes.child(
                    row().w_full().center_y().gap(12.)
                        .child(text(release.badge()).font(TextStyle::new(16., 650.)).color(k.c.text_accent).role("heading").level(2))
                        .child(el().h(1.).grow(1.).fill(k.c.border_base).a11y_hidden()),
                );
            }
            for section in &release.sections {
                let mut group = col()
                    .w_full()
                    .gap(10.)
                    .child(text(section.title.to_owned()).font(TextStyle::new(15., 600.)).color(k.c.text_base).wrap_anywhere().w_full().role("heading").level(if multiple { 3 } else { 2 }));
                for bullet in &section.bullets {
                    group = group.child(
                        row()
                            .w_full()
                            .items_start()
                            .gap(10.)
                            .child(el().size(6., 6.).radius(3.).fill(k.c.bg_accent).mt(8.))
                            .child(
                                text((*bullet).to_owned())
                                    .font(TextStyle::new(15., 440.).lh(22.))
                                    .color(k.c.text_muted)
                                    .wrap_anywhere()
                                    .grow(1.)
                                    .min_w(0.),
                            ),
                    );
                }
                notes = notes.child(group);
            }
            body = body.child(notes);
        }
        if news.has_more() {
            let more = el()
                .key("whats-new-more")
                .role("button")
                .label(t::show_all())
                .focusable(true)
                .press_on_return()
                .on_press(|h: &mut H, tx: &mut Tx| {
                    h.mobile().whats_new.show_all();
                    tx.focus("whats-new-body", tx.by_keys());
                })
                .h(48.)
                .min_w(48.)
                .center()
                .px(12.)
                .child(row().gap(6.).center_y()
                    .child(icon(&ic::CHEVRON_DOWN, 14.).color(k.c.icon_base))
                    .child(text(t::show_all()).font(k.ty.ui_medium).color(k.c.text_base)));
            body = body.child(row().w_full().center().child(more));
        }
        let y = if centered { top + (h-top-bottom-height) / 2. } else { h - bottom - height };
        let panel = col()
            .key("whats-new-dialog")
            .dir(if s.rtl() { rune::Direction::Rtl } else { rune::Direction::Ltr })
            .absolute(x, y + s.sheet_offset)
            .size(width, if centered { height } else { height + bottom + 16. })
            .radius(16.)
            .border(1., k.c.border_base)
            .fill(k.c.bg_base)
            .px(16.)
            .role("dialog")
            .label(if multiple { t::whats_new().to_owned() } else { t::whats_new_in(releases::current().version) })
            .child(head)
            .child(body)
            .child(el().h(if centered { 12. } else { bottom + 28. }))
            .modal(true, |h: &mut H| h.mobile().dismiss_whats_new());
        root.child(el().absolute(0., 0.).size(w, h).fill(Color::BLACK.alpha(0.35)).a11y_hidden()).child(panel)
    }

    /// On its own above the dock; over the status pills, it tops their stack (`ui.rs`).
    pub(super) fn whats_new_toast(&self, root: El) -> El {
        let s = self.s;
        let w = s.viewport[0];
        let width = (w - 32.).clamp(1., 560.);
        let bottom = if s.doc.is_some() { 102. } else { 24. };
        root.child(self.whats_new_card(width).pin(Some((w - width) / 2.), None, None, Some(s.view_insets()[2] + bottom)))
    }

    pub(super) fn whats_new_card(&self, width: f32) -> El {
        let k = self.k;
        let version = releases::current().version;
        row()
            .key("whats-new-toast")
            .dir(if self.s.rtl() { rune::Direction::Rtl } else { rune::Direction::Ltr })
            .w(width)
            .min_h(56.)
            .center_y()
            .padding(4.)
            .radius(TOAST_RADIUS)
            .fill(k.c.bg_base)
            .border(1., k.c.border_base)
            .role("status")
            .on_escape(|h: &mut H, _: &mut Tx| h.mobile().dismiss_whats_new_notice())
            .on_hover_change(|h: &mut H, over, tx| {
                if let Some(timer) = h.mobile().whats_new_timer.as_mut() {
                    timer.hover(over, tx);
                }
            })
            .child(
                text(t::now_using(version))
                    .font(k.ty.ui)
                    .color(k.c.text_base)
                    .wrap()
                    .grow(1.)
                    .min_w(0.)
                    .px(8.),
            )
            .child(self.glyph(t::close(), &ic::CLOSE, MobileView::dismiss_whats_new_notice).key("dismiss-whats-new"))
            .child(
                self.primary(t::see_whats_new(), |s| {
                    s.show(None);
                    s.open_whats_new();
                })
                .key("see-whats-new")
                .shrink(),
            )
            .children(self.s.whats_new_timer.as_ref().map(|timer| timer.line("whats-new-toast-time", width, TOAST_RADIUS, k)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn headless() -> Runtime<MobileView> {
        let mut rt = Runtime::new(
            MobileView::new(),
            |s, _| s.view(crate::kit(s.dark)),
            (390., 844.),
            Env::new(false, 1.),
        );
        rt.frame(0.);
        rt
    }

    #[test]
    fn upgrade_sheet_scrolls_to_the_oldest_unseen_release() {
        use rune::{Key, KeyEvent, Mods};
        let mut rt = headless();
        rt.state.whats_new = releases::launch(&mut Some("1.8.3".into()));
        rt.state.open_whats_new();
        rt.invalidate();
        rt.frame(0.);
        rt.settle_all();
        let issues = rt.a11y_audit();
        assert!(issues.is_empty(), "{issues:?}");
        assert!(rt.presented("whats-new-release-1.8.3").is_none());
        rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
        rt.frame(1. / 60.);
        let [_, y, _, h] = rt.presented("whats-new-body").unwrap().0;
        let [_, top, _, height] = rt.presented("whats-new-release-1.8.4").unwrap().0;
        assert!(top + height > y && top + height <= y + h);
        for key in [Key::Tab, Key::Enter] {
            rt.key(KeyEvent { key, mods: Mods::default() });
            rt.frame(1. / 60.);
            rt.settle_all();
        }
        assert_eq!(rt.presented_focus_key(), Some("whats-new-body"));
        assert!(rt.presented("whats-new-release-1.8.3").is_some());
        assert!(!rt.state.whats_new.has_more());
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1. / 60.);
        assert!(!rt.state.whats_new.open);
    }

    #[test]
    fn toast_auto_dismisses_after_six_seconds_and_respects_sheet_and_hover() {
        let mut seen = Some("0.9.0".to_string());
        let mut rt = headless();
        rt.state.whats_new = releases::launch(&mut seen);
        assert!(rt.state.whats_new.notice);

        // First tick starts the 6 s countdown and mounts the toast with its draining line.
        let t0 = Instant::now();
        assert_eq!(rt.state.tick_whats_new_at(t0), (true, Some(SHOWN)));
        assert_eq!(rt.state.whats_new_timer.as_ref().and_then(|t| t.until), Some(t0 + SHOWN));
        rt.invalidate();
        rt.frame(1. / 60.);
        assert!(rt.presented("whats-new-toast").is_some());
        assert!(rt.presented("whats-new-toast-time").is_some());

        // While a sheet hides the toast, it does not expire unseen and restarts once closed.
        rt.state.sheet = Some(Sheet::Settings);
        assert_eq!(rt.state.tick_whats_new_at(t0 + SHOWN + Duration::from_secs(60)), (false, None));
        assert!(rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        rt.state.sheet = None;
        let t1 = Instant::now();
        assert_eq!(rt.state.tick_whats_new_at(t1), (true, Some(SHOWN)));

        // Hover pauses the countdown; leaving resumes from the remaining time.
        let (x, y) = rt.find("whats-new-toast").expect("toast center");
        rt.pointer_move(x, y);
        rt.frame(1. / 60.);
        assert!(rt.state.whats_new_timer.as_ref().expect("timer kept").until.is_none());
        assert_eq!(rt.state.tick_whats_new_at(t1 + SHOWN + Duration::from_secs(60)), (false, None));
        assert!(rt.state.whats_new.notice);
        rt.pointer_move(0., 0.);
        rt.frame(1. / 60.);
        let until = rt.state.whats_new_timer.as_ref().and_then(|t| t.until).expect("timer resumed");
        assert_eq!(rt.state.tick_whats_new_at(until - Duration::from_millis(1)), (false, Some(Duration::from_millis(1))));
        assert!(rt.state.whats_new.notice);

        // Expiry through MobileView::poll dismisses the toast and clears the timer.
        rt.state.whats_new_timer.as_mut().expect("timer active").until = Some(Instant::now());
        let mut changed = false;
        rt.update(|s, tx| changed = s.poll(0., tx));
        assert!(changed);
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        rt.frame(1. / 60.);
        assert!(rt.find("whats-new-toast").is_none());
        assert!(!releases::launch(&mut seen).notice);

        // Clicking "See what's new" and "Close" both clear the timer cleanly.
        rt.state.whats_new.notice = true;
        rt.update(|s, tx| { s.poll(0., tx); });
        rt.frame(1. / 60.);
        assert!(rt.state.whats_new_timer.is_some());
        rt.try_click("see-whats-new").expect("click see-whats-new");
        rt.frame(1. / 60.);
        assert!(rt.state.whats_new.open);
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        rt.state.dismiss_whats_new();

        rt.state.whats_new.notice = true;
        rt.update(|s, tx| { s.poll(0., tx); });
        rt.frame(1. / 60.);
        assert!(rt.state.whats_new_timer.is_some());
        rt.try_click("dismiss-whats-new").expect("click dismiss-whats-new");
        rt.frame(1. / 60.);
        assert!(!rt.state.whats_new.open);
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
    }
}
