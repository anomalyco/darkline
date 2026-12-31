//! Record the version once at launch, so even a quit without dismissing the notice
//! won't offer the same update twice.

use crate::app::App;
use crate::chrome::Countdown;
use reader_i18n::t;
use reader_view_core::releases::{self, Release, Section, WhatsNew};
use rune::time::Instant;
use rune::{El, ScrollSpec, TextStyle, Transition, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar, Toast};
use rune_theme_opencode::icons as ic;
use std::time::Duration;

pub(crate) const LAST_SEEN: &str = "last_seen_version";

/// How long the post-update toast stays unless the pointer rests on it: slightly longer than a
/// bare 5 s confirmation so there is time to reach "See what's new".
const SHOWN: Duration = Duration::from_secs(6);
/// The kit's toast is 320 pt wide by default, its corners 8.
const TOAST_W: f32 = 320.0;
const TOAST_RADIUS: f32 = 8.0;

pub fn launch() -> releases::WhatsNew {
    let mut state = crate::config::state();
    let mut seen = state.get::<String>(LAST_SEEN);
    let changed = seen.as_deref() != Some(releases::current().version);
    let news = releases::launch(&mut seen);
    if changed && let Err(e) = state.set(LAST_SEEN, &seen) {
        tracing::warn!("can't keep the last seen version: {e:?}");
    }
    news
}

pub fn open(s: &mut App, tx: &mut Tx) {
    tx.animated();
    s.whats_new.show();
    s.whats_new_timer = None;
}

pub fn dismiss(s: &mut App) {
    s.whats_new.notice = false;
    s.whats_new_timer = None;
}

pub fn close(s: &mut App) {
    s.whats_new.open = false;
}

fn hover(s: &mut App, over: bool, tx: &mut Tx) {
    if let Some(timer) = s.whats_new_timer.as_mut() {
        timer.hover(over, tx);
    }
}

/// The toast's time: started once the notice is shown, held while the updater toast owns its slot,
/// gone once it expires, else a wake when due.
pub fn tick(s: &mut App, tx: &mut Tx) -> bool {
    let (changed, wake) = tick_at(s, Instant::now(), crate::updater::view::has_toast(s));
    if let Some(delay) = wake {
        tx.wake_after(delay);
    }
    changed
}

fn tick_at(s: &mut App, now: Instant, occluded: bool) -> (bool, Option<Duration>) {
    // While the updater toast replaces this one (`lib.rs`), drop the timer so the notice neither
    // expires unseen nor returns stuck paused from a prior hover; it starts fresh once visible.
    if !s.whats_new.notice || s.whats_new.open || occluded {
        s.whats_new_timer = None;
        return (false, None);
    }
    let Some(timer) = &s.whats_new_timer else {
        s.whats_new_timer = Some(Countdown::new(SHOWN, now));
        return (true, Some(SHOWN));
    };
    let Some(until) = timer.until else {
        return (false, None);
    };
    if now >= until {
        dismiss(s);
        return (true, None);
    }
    (false, Some(until - now))
}

fn version_pill(k: &Kit, badge: String) -> El {
    let c = &k.c;
    row()
        .key("whats-new-version")
        .h(22.0)
        .px(8.0)
        .radius(11.0)
        .center()
        .shrink()
        .fill(c.bg_accent.alpha(0.12))
        .border(1.0, c.bg_accent.alpha(0.24))
        .child(
            text(badge)
                .font(TextStyle { size: 12.0, weight: 600.0, ..k.ty.ui_medium }.features(crate::chrome::TNUM))
                .color(c.text_accent),
        )
}

fn mark(k: &Kit, size: f32) -> El {
    let c = &k.c;
    el()
        .size(size, size)
        .radius(size * 0.28)
        .fill(c.bg_accent.alpha(0.12))
        .border(1.0, c.bg_accent.alpha(0.18))
        .center()
        .a11y_hidden()
        .child(rune::icon(&ic::OUTLINE_LIST_CHANGELOG, size * 0.5).color(c.icon_accent))
}

fn header(k: &Kit, news: &WhatsNew, close_button: El, compact: bool) -> El {
    let c = &k.c;
    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .px(20.0)
        .py(if compact { 10.0 } else { 19.0 })
        .children((!compact).then(|| mark(k, 38.0)))
        // The title and pill share one line where they fit; a longer translation wraps whole
        // instead of cutting either short.
        .child(
            row()
                .key("whats-new-title")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(10.0)
                .center_y()
                .flex_wrap()
                .child(text(t::whats_new()).font(crate::about::display(k, if compact { 18.0 } else { 23.0 })).wrap_anywhere().min_w(0.0).color(c.text_strong).role("heading").level(1))
                .child(version_pill(k, news.badge())),
        )
        .child(close_button)
}

fn section(k: &Kit, key: &str, section: &Section<'_>, multiple: bool) -> El {
    let c = &k.c;
    let accent = c.bg_accent;
    let title_font = TextStyle { size: 14.0, weight: 650.0, tracking: -0.18, ..k.ty.ui_medium }.lh(18.0);
    let group = col().key(format!("whats-new-section-{key}")).w_full().gap(8.0);
    let group = if multiple { group } else { group.padding(14.0).radius(10.0).fill(c.layer_02) };
    group
        .child(text(section.title.to_string()).font(title_font).color(c.text_strong).wrap_anywhere().w_full().role("heading").level(if multiple { 3 } else { 2 }))
        .children(section.bullets.iter().enumerate().map(|(i, bullet)| {
            row()
                .key(format!("whats-new-bullet-{key}-{i}"))
                .w_full()
                .gap(10.0)
                .items_start()
                // 4 pt against the 20 pt first line: (20 − 4) / 2 = 8.
                .child(el().size(4.0, 4.0).radius(2.0).fill(accent).mt(8.0).shrink())
                .child(text((*bullet).to_string()).font(k.ty.ui.lh(20.0)).color(c.text_base).wrap_anywhere().grow(1.0).shrink().min_w(0.0))
        }))
}

fn release_notes(k: &Kit, release: &Release<'_>, multiple: bool) -> El {
    let version = release.version;
    let mut notes = col().key(format!("whats-new-release-{version}")).dir(rune::Direction::Ltr).w_full().gap(12.0);
    if multiple {
        let font = TextStyle { size: 16.0, weight: 650.0, ..k.ty.ui_medium }.features(crate::chrome::TNUM);
        notes = notes.child(
            row().w_full().items_center().gap(12.0)
                .child(text(release.badge()).font(font).color(k.c.text_accent).role("heading").level(2))
                .child(el().h(1.0).grow(1.0).fill(k.c.border_muted).a11y_hidden()),
        );
    }
    notes.children(release.sections.iter().enumerate().map(|(i, item)| section(k, &format!("{version}-{i}"), item, multiple)))
}

fn body(k: &Kit, news: &WhatsNew) -> El {
    let releases = news.releases();
    let mut content = col().w_full().gap(24.0).px(20.0).py(16.0)
        .children(releases.iter().map(|r| release_notes(k, r, releases.len() > 1)));
    if news.has_more() {
        let more = Button::new(t::show_all())
            .icon(&ic::CHEVRON_DOWN)
            .variant(ButtonVariant::Ghost)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.whats_new.show_all();
                tx.focus("whats-new-scroll", tx.by_keys());
            })
            .build(k)
            .key("whats-new-more");
        content = content.child(row().w_full().center().child(more));
    }
    col()
        .key("whats-new-scroll")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .key_scroll(rune::KeyScroll::new().page_overlap(40.0))
        .scroll_edge_fade(16.0)
        .scroll_margin(16.0)
        .focusable(true)
        .autofocus()
        .role("document")
        .label(t::whats_new())
        .child(content)
        .scroll_bar(k)
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>, width: f32) {
    if !s.whats_new.open {
        return;
    }
    let news = &s.whats_new;
    let multiple = news.releases().len() > 1;
    let c = &k.c;
    let close_button = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .help(t::close())
        .on_press(close)
        .build(k)
        .key("close-whats-new")
        .preserve_focus_on_press(true);
    let card = col()
        .key("whats-new-dialog")
        .role("dialog")
        .label(if multiple { t::whats_new().to_owned() } else { t::whats_new_in(releases::current().version) })
        .w_full().max_w(490.0).shrink().max_h(if multiple { 600.0 } else { 450.0 })
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(header(k, news, close_button, width < 420.0))
        .child(el().w_full().h(1.0).fill(c.border_muted))
        .child(body(k, news))
        .modal(true, close);
    layer.push(el().key("whats-new-scrim").absolute(0.0, 0.0).w_full().h_full().fill(c.scrim).a11y_hidden());
    layer.push(col().key("whats-new-layer").absolute(0.0, 0.0).w_full().h_full().padding(16.0).center().child(k.elevate(card, &k.elevation.overlay)));
}

pub fn toast(s: &App, k: &Kit, width: Option<f32>) -> Option<El> {
    if !s.whats_new.notice || s.whats_new.open {
        return None;
    }
    let version = releases::current().version;
    let c = &k.c;
    let see = Button::new(t::see_whats_new())
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(open)
        .build(k)
        .key("see-whats-new");
    let dismiss = Button::new(t::close())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .on_press(|s: &mut App, _: &mut Tx| dismiss(s))
        .build(k)
        .key("dismiss-whats-new");
    let actions = row().key("whats-new-actions").w_full().justify_end().gap(8.0).flex_wrap().children([dismiss, see]);
    let narrow = width.filter(|w| *w <= 600.0).map(|w| (w - 32.0).max(0.0));
    let toast_w = narrow.unwrap_or(TOAST_W);
    let toast = Toast::new("whats-new-toast", t::now_using(version))
        .wrap_title(true)
        .lead(rune::icon(&ic::OUTLINE_LIST_CHANGELOG, 16.0).color(c.icon_accent))
        .child(actions)
        .build(k)
        .children(s.whats_new_timer.as_ref().map(|timer| timer.line("whats-new-toast-time", toast_w, TOAST_RADIUS, k)))
        .on_hover_change(hover)
        .transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match narrow {
        Some(w) => toast.w(w).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn headless(size: (f32, f32)) -> Runtime<App> {
        let mut rt = crate::build_headless_app(size).headless_runtime(size, Env::new(false, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn pump(rt: &mut Runtime<App>) {
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn skipped_releases_are_readable_in_order_and_keyboard_scrolls_the_dialog() {
        use rune::{Key, KeyEvent, Mods};

        crate::init_headless_process();
        for (size, dark, scale, theme) in [
            ((1180., 860.), false, 1., crate::theme_color::DEFAULT),
            ((480., 360.), true, 1.5, 0),
            ((600., 480.), false, 1.5, 0),
            ((1180., 860.), true, 1., crate::theme_color::DEFAULT),
        ] {
            crate::theme_color::with_test(theme, || {
                let mut rt = crate::build_headless_app(size).headless_runtime(size, Env::new(dark, 1.));
                rt.set_system_text_scale(scale);
                rt.set_system_increased_contrast(theme == 0);
                rt.state.whats_new = releases::launch(&mut Some("1.9.12".into()));
                rt.update(open);
                pump(&mut rt);
                rt.settle_all();
                let issues = rt.a11y_audit();
                assert!(issues.is_empty(), "{issues:?}");
                let rect = |key: &str| rt.presented(key).unwrap_or_else(|| panic!("missing {key}")).0;
                let [x, y, w, h] = rect("whats-new-dialog");
                assert!(x >= 0. && y >= 0. && x + w <= size.0 && y + h <= size.1);
                let [sx, sy, sw, sh] = rect("whats-new-scroll");
                let [cx, cy, cw, ch] = rect("close-whats-new");
                let [tx, ty, tw, th] = rect("whats-new-title");
                assert!(cx + cw <= tx || tx + tw <= cx);
                assert!(ty + th <= sy && cy + ch <= sy && sh > 40.);
                let mut bottom = sy;
                for patch in (13..=18).rev() {
                    let [rx, ry, rw, rh] = rect(&format!("whats-new-release-1.9.{patch}"));
                    assert!(rx >= sx && rx + rw <= sx + sw && ry >= bottom && rh > 0.);
                    bottom = ry + rh;
                }
                assert!(rt.presented("whats-new-release-1.9.12").is_none());
                let key = |key| KeyEvent { key, mods: Mods::default() };
                rt.key(key(Key::PageDown));
                pump(&mut rt);
                assert!(rt.scroll_offset_f64("whats-new-scroll").unwrap().1 > 0.);
                rt.key(key(Key::End));
                pump(&mut rt);
                assert_eq!(rt.scroll_at_bottom("whats-new-scroll"), Some(true));
                rt.key(key(Key::Escape));
                pump(&mut rt);
                assert!(!rt.state.whats_new.open);
            });
        }
    }

    #[test]
    fn manual_history_expands_from_the_current_release() {
        let mut rt = headless((1180., 860.));
        rt.update(open);
        pump(&mut rt);
        assert_eq!(rt.state.whats_new.releases().len(), 1);
        // Space presses a focused button on every platform; macOS leaves Return to default buttons.
        for key in [rune::Key::Tab, rune::Key::Text(" ".into())] {
            rt.key(rune::KeyEvent { key, mods: rune::Mods::default() });
            pump(&mut rt);
        }
        assert_eq!(rt.presented_focus_key(), Some("whats-new-scroll"));
        assert!(!rt.state.whats_new.has_more());
        assert!(rt.find("whats-new-more").is_none());
        assert!(rt.scroll_max_f64("whats-new-scroll").unwrap().1 > 0.);
    }

    #[test]
    fn toast_countdown_pauses_on_hover_resumes_and_auto_dismisses() {
        let mut seen = Some("0.9.0".to_string());
        let mut rt = headless((1180.0, 860.0));
        rt.state.whats_new = releases::launch(&mut seen);
        assert!(rt.state.whats_new.notice);
        assert_eq!(seen.as_deref(), Some(releases::current().version));

        // Real app::poll starts the countdown and mounts the toast with its line.
        let t0 = Instant::now();
        pump(&mut rt);
        assert!(rt.state.whats_new_timer.as_ref().and_then(|t| t.until).is_some(), "app::poll started countdown");
        let (toast_rect, _) = rt.presented("whats-new-toast").expect("toast visible");
        let (line_rect, _) = rt.presented("whats-new-toast-time").expect("countdown line visible");
        assert_eq!(toast_rect[2], TOAST_W);
        assert_eq!(line_rect[2], TOAST_W);

        // While the updater toast holds the slot, the notice does not expire off-screen.
        assert_eq!(tick_at(&mut rt.state, t0 + SHOWN + Duration::from_secs(60), true), (false, None));
        assert!(rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        pump(&mut rt);
        assert!(rt.state.whats_new_timer.as_ref().and_then(|t| t.until).is_some(), "countdown restarts once visible");

        // Hover pauses the countdown so it does not dismiss while the pointer rests on it.
        let (x, y) = rt.find("whats-new-toast").expect("toast center");
        rt.pointer_move(x, y);
        pump(&mut rt);
        assert!(rt.state.whats_new_timer.as_ref().expect("timer kept").until.is_none());
        assert_eq!(tick_at(&mut rt.state, t0 + SHOWN + Duration::from_secs(60), false), (false, None));
        assert!(rt.state.whats_new.notice);

        // Leaving resumes from the remaining time.
        rt.pointer_move(0.0, 0.0);
        pump(&mut rt);
        let until = rt.state.whats_new_timer.as_ref().and_then(|t| t.until).expect("timer resumed");
        assert_eq!(tick_at(&mut rt.state, until - Duration::from_millis(1), false), (false, Some(Duration::from_millis(1))));
        assert!(rt.state.whats_new.notice);

        // Expiry through app::poll dismisses the toast, clears the timer, and keeps the version seen.
        rt.state.whats_new_timer.as_mut().expect("timer active").until = Some(Instant::now());
        pump(&mut rt);
        rt.settle_all();
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        assert!(rt.find("whats-new-toast").is_none());
        assert!(!releases::launch(&mut seen).notice);
        assert!(crate::commands::all().iter().any(|c| c.is_command() && c.id() == "whats-new"));
    }

    #[test]
    fn see_whats_new_and_close_clear_toast_and_timer() {
        let mut rt = headless((1180.0, 860.0));
        rt.state.whats_new.notice = true;
        pump(&mut rt);
        assert!(rt.state.whats_new_timer.is_some());

        rt.try_click("see-whats-new").expect("click see-whats-new");
        pump(&mut rt);
        rt.settle_all();
        assert!(rt.state.whats_new.open);
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
        assert!(rt.find("whats-new-toast").is_none());

        // Close dismisses cleanly without opening the dialog; narrow width matches the line width.
        let mut rt = headless((520.0, 700.0));
        rt.state.whats_new.notice = true;
        pump(&mut rt);
        let (toast_rect, _) = rt.presented("whats-new-toast").expect("toast visible");
        let (line_rect, _) = rt.presented("whats-new-toast-time").expect("countdown line visible");
        assert_eq!(toast_rect[2], 488.0);
        assert_eq!(line_rect[2], 488.0);

        rt.try_click("dismiss-whats-new").expect("click dismiss-whats-new");
        pump(&mut rt);
        assert!(!rt.state.whats_new.open);
        assert!(!rt.state.whats_new.notice);
        assert!(rt.state.whats_new_timer.is_none());
    }
}
