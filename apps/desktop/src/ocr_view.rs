//! The browser build's text recognition prompt (`ocr::web_prompt`): the download offer as an
//! in-flow bar at the frame's foot, and a pill for how far a download or a batch is and what went
//! wrong. Every build has it; only the browser's `web_prompt` ever returns one.

use crate::app::App;
use crate::chrome::{Details, Failed, TNUM};
use crate::ocr_types::{WebOcrErrorKind, WebOcrPrompt};
use reader_i18n::t;
use rune::{El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

/// The download offer as an in-flow bar at the foot of the frame (`chrome::frame`), so it shrinks
/// the page's viewport instead of covering the foot of a page.
pub fn consent_row(s: &App, k: &Kit) -> Option<El> {
    match crate::ocr::web_prompt(s)? {
        WebOcrPrompt::Consent { bytes } => Some(consent_row_el(bytes, k)),
        _ => None,
    }
}

/// `consent_row`'s bar, from the download's size alone (the layout test builds it this way).
fn consent_row_el(bytes: u64, k: &Kit) -> El {
    let shown = crate::edit::document::size_text(bytes);
    let label = t::ocr_web_consent(&shown);
    let lead = words(label.clone(), k);
    let trail = row()
        .gap(6.0)
        .center_y()
        .shrink_by(0.0)
        .child(Button::new(t::ocr_web_download(&shown)).variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(crate::ocr::accept_download).build(k).key("ocr-web-download"))
        .child(Button::new(t::ocr_web_not_now()).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Small).on_press(crate::ocr::dismiss_download).build(k).key("ocr-web-not-now"));
    col()
        .key("ocr-web-consent")
        .role("region")
        .label(label)
        .w_full()
        .min_h(crate::chrome::ROW_H)
        .fill(k.c.bg_base)
        .child(el().w_full().h(1.0).fill(k.c.border_muted))
        .child(
            row()
                .w_full()
                .min_h(crate::chrome::ROW_H - 1.0)
                .px(12.0)
                .py(4.0)
                .gaps(4.0, 8.0)
                .center_y()
                .justify_between()
                .flex_wrap()
                .child(lead)
                .child(trail),
        )
}

/// The prompt's pill, for the viewer's pill row (`chrome::pills`' `below`). The download offer
/// is the frame's row instead (`consent_row`): it must not cover a page.
pub fn pill(prompt: WebOcrPrompt, k: &Kit) -> Option<El> {
    let size = crate::edit::document::size_text;
    Some(match prompt {
        WebOcrPrompt::Consent { .. } => return None,
        WebOcrPrompt::Downloading { loaded, total } => {
            let label = if total > 0 { t::ocr_web_downloading_size(size(loaded.min(total)), size(total)) } else { t::ocr_web_downloading().to_string() };
            let share = if total > 0 { loaded as f32 / total as f32 } else { 0.0 };
            busy("ocr-web-downloading", label, share, crate::ocr::cancel_download, k)
        }
        WebOcrPrompt::Batch { done, total, saving } => {
            // The page being read, from 1; saving counts those read.
            let label = if saving { t::ocr_web_preparing(done.min(total), total) } else { t::ocr_web_recognising((done + 1).min(total), total) };
            busy("ocr-web-batch", label, done as f32 / total.max(1) as f32, crate::ocr::cancel_batch, k)
        }
        WebOcrPrompt::Saving => crate::chrome::lifted(crate::chrome::note("ocr-web-saving".into(), t::ocr_web_saving(), k).role("status"), k),
        WebOcrPrompt::Error { kind, detail, details_open } => {
            let (title, about) = match kind {
                WebOcrErrorKind::DownloadOffline => (t::ocr_web_download_failed(), Some(t::ocr_web_offline())),
                WebOcrErrorKind::DownloadCorrupt => (t::ocr_web_download_failed(), Some(t::ocr_web_damaged())),
                WebOcrErrorKind::DownloadFailed => (t::ocr_web_download_failed(), None),
                WebOcrErrorKind::PageFailed => (t::ocr_web_page_failed(), None),
                WebOcrErrorKind::SaveFailed => (t::ocr_web_save_failed(), None),
            };
            crate::chrome::error_pill(
                Failed {
                    key: "ocr-web-error",
                    title: title.to_string(),
                    about: about.map(str::to_string),
                    fix: Some(crate::chrome::fix("ocr-web-retry", t::ocr_models_try_again(), |s: &mut App, _| crate::ocr::retry_error(s), k)),
                    details: (!detail.is_empty()).then_some(Details { why: detail, shown: details_open, toggle: crate::ocr::toggle_error_details }),
                    close: crate::ocr::dismiss_error,
                },
                k,
            )
        }
    })
}

/// A pill's words, wrapping on a narrow window.
fn words(words: String, k: &Kit) -> El {
    text(words).font(k.ty.small_medium.features(TNUM)).color(k.c.text_muted).wrap().shrink().min_w(0.0)
}

/// The capsule, as the error pill's (DESIGN.md: bars and pills): 28 pt, its items 4 in, on the base
/// surface, 16 from the sides; it grows with its words, never its corners.
fn capsule(key: &'static str, lead: El, k: &Kit) -> El {
    row().key(key).min_h(28.0).pl(12.0).pr(4.0).gap(6.0).radius(14.0).center_y().shrink().min_w(0.0).fill(k.c.bg_base).child(lead)
}

/// Work under way: its words and a thin line filling linearly, and Cancel.
fn busy(key: &'static str, label: String, share: f32, cancel: fn(&mut App), k: &Kit) -> El {
    let share = share.clamp(0.0, 1.0);
    let c = &k.c;
    let line = row()
        .key("ocr-web-line")
        .role("progressbar")
        .label(label.clone())
        .range_value(f64::from(share), 0.0, 1.0)
        .w_full()
        .h(2.0)
        .radius(1.0)
        .clip_rounded(1.0)
        .fill(c.border_muted)
        .child(el().h_full().w_frac(share).fill(c.bg_accent));
    let lead = col().shrink().min_w(0.0).py(5.0).gap(3.0).child(words(label, k)).child(line);
    let p = capsule(key, lead, k).role("status").child(Button::new(t::cancel()).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Small).on_press(cancel).build(k).key(format!("{key}-cancel")));
    centred(p, k)
}

/// Lifted and centred in the pill row, 16 from the sides.
fn centred(p: El, k: &Kit) -> El {
    row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, Env, Runtime};

    /// A frame-like column: the pages grow into what the foot bar leaves, as `chrome::frame` lays
    /// them out.
    fn layout(bytes: u64, size: (f32, f32)) -> Runtime<u64> {
        fn view(bytes: &u64, _: &mut Cx<u64>) -> El {
            let k = crate::chrome::kit(false);
            col().w_full().h_full().child(
                col()
                    .key("frame-clip")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(col().key("document").w_full().grow(1.0).min_h(0.0).child(el().key("page").w_full().grow(1.0).fill(k.c.bg_deep)))
                    .child(consent_row_el(*bytes, k)),
            )
        }
        let mut rt = Runtime::new(bytes, view, size, Env::new(false, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn rect(rt: &Runtime<u64>, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map_or_else(|| panic!("{key} is laid out"), |e| e.rect)
    }

    fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
    }

    /// The offer's bar sits below the pages and never over them, on a desktop window and a narrow
    /// phone: its buttons are inside it, apart, and in the accessibility tree.
    #[test]
    fn the_download_offer_is_an_in_flow_bar_below_the_pages() {
        for size in [(1280.0, 800.0), (360.0, 780.0)] {
            let rt = layout(5_700_000, size);
            let page = rect(&rt, "document");
            let row = rect(&rt, "ocr-web-consent");
            let download = rect(&rt, "ocr-web-download");
            let not_now = rect(&rt, "ocr-web-not-now");
            assert!(page[3] > 0.0, "{size:?}: the pages have no height ({page:?})");
            assert!(row[1] >= page[1] + page[3] - 0.01, "{size:?}: the offer ({row:?}) overlaps the page's foot ({page:?})");
            assert!(row[3] >= crate::chrome::ROW_H - 0.01 && row[1] + row[3] <= size.1 + 0.01, "{size:?}: the offer ({row:?}) isn't a bar at the frame's foot ({size:?})");
            for (name, b) in [("Download", download), ("Not now", not_now)] {
                assert!(b[2] > 0.0 && b[3] > 0.0, "{size:?}: {name} has no size ({b:?})");
                assert!(b[0] >= row[0] && b[0] + b[2] <= row[0] + row[2] && b[1] >= row[1] && b[1] + b[3] <= row[1] + row[3], "{size:?}: {name} ({b:?}) is outside the bar ({row:?})");
            }
            assert!(!overlaps(download, not_now), "{size:?}: the buttons overlap ({download:?}, {not_now:?})");
            let tree = rt.accessibility_json().to_string();
            for key in ["ocr-web-consent", "ocr-web-download", "ocr-web-not-now"] {
                assert!(tree.contains(&format!("\"key\":\"{key}\"")), "{size:?}: {key} is missing from the accessibility tree: {tree}");
            }
        }
    }
}
