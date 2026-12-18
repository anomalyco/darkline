//! Record the version once at launch, so even a quit without dismissing the notice
//! won't offer the same update twice.

use crate::app::App;
use reader_i18n::t;
use reader_view_core::releases::{self, Release, Section};
use rune::{El, ScrollSpec, TextStyle, Transition, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar, Toast};
use rune_theme_opencode::icons as ic;

pub(crate) const LAST_SEEN: &str = "last_seen_version";

pub fn launch() -> releases::WhatsNew {
    let mut state = crate::config::state();
    let mut seen = state.get::<String>(LAST_SEEN);
    let first = seen.is_none();
    let news = releases::launch(&mut seen);
    if (first || news.notice) && let Err(e) = state.set(LAST_SEEN, &seen) {
        tracing::warn!("can't keep the last seen version: {e:?}");
    }
    news
}

pub fn open(s: &mut App, tx: &mut Tx) {
    tx.animated();
    s.whats_new.show();
}

pub fn close(s: &mut App) {
    s.whats_new.open = false;
}

fn version_pill(k: &Kit, version: &str) -> El {
    let badge = format!("v{version}");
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

fn header(k: &Kit, release: &Release<'_>, close_button: El) -> El {
    let c = &k.c;
    let version = release.version;
    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .px(20.0)
        .pt(20.0)
        .pb(18.0)
        .child(mark(k, 38.0))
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
                .child(text(t::whats_new()).font(crate::about::display(k, 23.0)).color(c.text_strong))
                .child(version_pill(k, version)),
        )
        .child(close_button)
}

/// One release note section: its heading preceded by an accent dot, then its bullets with smaller
/// accent dots aligned to the first line. On a slightly raised surface so the group reads as one.
fn section(k: &Kit, index: usize, section: &Section<'_>) -> El {
    let c = &k.c;
    let accent = c.bg_accent;
    let title_font = TextStyle { size: 13.0, weight: 650.0, tracking: -0.013 * 13.0, ..k.ty.ui_medium }.lh(18.0);
    col()
        .key(format!("whats-new-section-{index}"))
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(10.0)
        .fill(c.layer_02)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(el().size(6.0, 6.0).radius(3.0).fill(accent).shrink())
                .child(text(section.title.to_string()).font(title_font).color(c.text_strong).wrap().grow(1.0).shrink().min_w(0.0)),
        )
        .children(section.bullets.iter().enumerate().map(|(i, bullet)| {
            row()
                .key(format!("whats-new-bullet-{index}-{i}"))
                .w_full()
                .gap(10.0)
                .items_start()
                // 4 pt against the 20 pt first line: (20 − 4) / 2 = 8.
                .child(el().size(4.0, 4.0).radius(2.0).fill(accent).mt(8.0).shrink())
                .child(text((*bullet).to_string()).font(k.ty.ui.lh(20.0)).color(c.text_base).wrap().grow(1.0).shrink().min_w(0.0))
        }))
}

/// The notes, scrolling inside the fixed card when a translation runs long.
fn body(k: &Kit, release: &Release<'_>) -> El {
    let sections = release.sections.iter().enumerate().map(|(i, item)| section(k, i, item));
    col()
        .key("whats-new-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(col().w_full().gap(12.0).px(20.0).py(16.0).children(sections))
        .scroll_bar(k)
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !s.whats_new.open {
        return;
    }
    let release = releases::current();
    let c = &k.c;
    let close_button = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label(t::close())
        .on_press(close)
        .build(k)
        .key("close-whats-new")
        .preserve_focus_on_press(true);
    let card = col()
        .key("whats-new-dialog")
        .role("dialog")
        .label(t::whats_new_in(release.version))
        .w_full().max_w(490.0).h_full().max_h(510.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(header(k, release, close_button))
        .child(el().w_full().h(1.0).fill(c.border_muted))
        .child(body(k, release))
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
        .on_press(|s: &mut App, _: &mut Tx| s.whats_new.notice = false)
        .build(k)
        .key("dismiss-whats-new");
    // Aligned with the title (16 pt icon + 12 pt gap) as the kit's own actions are, wrapping when
    // a translation needs the width.
    let actions = row().key("whats-new-actions").w_full().pl(28.0).gap(8.0).flex_wrap().children([see, dismiss]);
    let toast = Toast::new("whats-new-toast", t::now_using(version))
        .wrap_title(true)
        .lead(rune::icon(&ic::OUTLINE_LIST_CHANGELOG, 16.0).color(c.icon_accent))
        .child(actions)
        .build(k)
        .transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match width.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}
