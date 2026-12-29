//! Text recognition's prompt (`ocr::web_prompt`): a pill for how far the models' download or a
//! batch is, saving a searchable PDF, its completion toast, and what went wrong. Shared by the
//! desktop and browser builds.

use crate::app::App;
use crate::chrome::{Details, Failed, TNUM};
use crate::ocr_types::{DoneKind, WebOcrErrorKind, WebOcrPrompt};
use reader_i18n::t;
use rune::{El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use rune_theme_opencode::icons as ic;

/// The prompt's pill, for the viewer's pill row (`chrome::pills`' `below`).
pub fn pill(prompt: WebOcrPrompt, k: &Kit) -> Option<El> {
    let size = crate::edit::document::size_text;
    Some(match prompt {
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
        WebOcrPrompt::Saving { done, total } => {
            let done = done.min(total);
            let label = if total > 0 && done < total { t::ocr_web_saving_progress(done, total) } else { t::ocr_web_saving().to_string() };
            busy("ocr-web-saving", label, WebOcrPrompt::saving_share(done, total), crate::ocr::cancel_batch, k)
        }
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
        .child(el().key("ocr-web-fill").h_full().w_frac(share).fill(c.bg_accent));
    let lead = col().shrink().min_w(0.0).py(5.0).gap(3.0).child(words(label, k)).child(line);
    let ck = crate::chrome::capsule_kit(k.dark);
    let p = capsule(key, lead, k).role("status").child(Button::new(t::cancel()).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Small).on_press(cancel).build(ck).key(format!("{key}-cancel")));
    centred(p, k)
}

/// Confirmation pill after `Recognise all pages` or saving a searchable PDF: a neutral pill with
/// its countdown line along the foot (DESIGN.md: hover pauses it). After `Recognise all pages`,
/// offers a one-click `Save searchable PDF…` button while that editable document is active.
pub fn done_pill(s: &App, k: &Kit) -> Option<El> {
    let (kind, msg, timer) = crate::ocr::done_toast(s)?;
    let viewport_w = s.viewport[0];
    match kind {
        DoneKind::Saved => Some(saved_done_pill(msg, timer, viewport_w, k)),
        DoneKind::Recognized { doc_id } => {
            let active_doc = s.tab().and_then(|t| t.doc.as_ref());
            // Hide the recognised toast when the user switches to a different tab so the action
            // never appears over an unrelated document.
            if !active_doc.is_some_and(|d| d.id() == doc_id) {
                return None;
            }
            let can_save = active_doc.is_some_and(|d| d.is_editable() && d.capabilities().supports_ocr());
            Some(recognized_done_pill(msg, timer, can_save, viewport_w, k))
        }
    }
}

fn saved_done_pill(msg: &str, timer: &crate::chrome::Countdown, viewport_w: f32, k: &Kit) -> El {
    let mut width = rune::text::measure(msg, &[], k.ty.small_medium, None).0.ceil() + 20.0;
    if viewport_w > 0.0 {
        width = width.min((viewport_w - 32.0).max(40.0));
    }
    let line = timer.line("ocr-saved-time", width, 12.0, k);
    let note = crate::chrome::note("ocr-saved-pill".into(), msg, k)
        .role("status")
        .child(line)
        .on_hover_change(crate::ocr::hover_done);
    crate::chrome::lifted(note, k)
}

fn recognized_done_pill(msg: &str, timer: &crate::chrome::Countdown, can_save: bool, viewport_w: f32, k: &Kit) -> El {
    let ck = crate::chrome::capsule_kit(k.dark);
    let msg_w = rune::text::measure(msg, &[], k.ty.small_medium, None).0.ceil();
    let save_w = if can_save {
        rune::text::measure(t::ocr_save_searchable(), &[], ck.ty.small_medium, None).0.ceil() + 22.0
    } else {
        0.0
    };
    let mut width = msg_w + save_w + 52.0;
    if viewport_w > 0.0 {
        width = width.min((viewport_w - 32.0).max(40.0));
    }
    let line = timer.line("ocr-recognized-time", width, 14.0, k);
    let lead = col().shrink().min_w(0.0).py(5.0).child(words(msg.to_string(), k));
    let mut p = capsule("ocr-recognized-pill", lead, k)
        .role("status")
        .child(line)
        .on_hover_change(crate::ocr::hover_done);
    if can_save {
        p = p.child(
            Button::new(t::ocr_save_searchable())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App, tx: &mut rune::Tx| {
                    crate::ocr::dismiss_done(s);
                    crate::ocr::save_searchable_pdf(s, tx);
                })
                .build(ck)
                .key("ocr-recognized-save"),
        );
    }
    p = p.child(
        IconButton::new(&ic::XMARK_SMALL)
            .variant(IconButtonVariant::GhostMuted)
            .help(t::close())
            .on_press(crate::ocr::dismiss_done)
            .build(ck)
            .key("ocr-recognized-close"),
    );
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

    /// The pill row over the pages, as `viewer::pane` stacks it at the pages' foot.
    fn layout(prompt: WebOcrPrompt, size: (f32, f32)) -> Runtime<WebOcrPrompt> {
        fn view(prompt: &WebOcrPrompt, _: &mut Cx<WebOcrPrompt>) -> El {
            let k = crate::chrome::kit(false);
            col().w_full().h_full().justify_end().pb(12.0).children(pill(prompt.clone(), k))
        }
        let mut rt = Runtime::new(prompt, view, size, Env::new(false, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    /// The download's pill (its Cancel the only say the person has, now that nothing asks first)
    /// and the error pill's fix keep their buttons whole and inside the window, on a phone and a
    /// desktop window, with their details open too.
    #[test]
    fn the_download_and_error_pills_keep_their_buttons_in_the_window() {
        let error = |details_open| WebOcrPrompt::Error { kind: WebOcrErrorKind::DownloadOffline, detail: "NetworkError when attempting to fetch resource.".into(), details_open };
        let cases = [
            (WebOcrPrompt::Downloading { loaded: 1_200_000, total: 5_700_000 }, &["ocr-web-line", "ocr-web-downloading-cancel"][..]),
            (WebOcrPrompt::Batch { done: 3, total: 120, saving: false }, &["ocr-web-line", "ocr-web-batch-cancel"][..]),
            (WebOcrPrompt::Batch { done: 3, total: 120, saving: true }, &["ocr-web-line", "ocr-web-batch-cancel"][..]),
            (WebOcrPrompt::Saving { done: 0, total: 12 }, &["ocr-web-line", "ocr-web-saving-cancel"][..]),
            (WebOcrPrompt::Saving { done: 3, total: 12 }, &["ocr-web-line", "ocr-web-saving-cancel"][..]),
            (WebOcrPrompt::Saving { done: 12, total: 12 }, &["ocr-web-line", "ocr-web-saving-cancel"][..]),
            (WebOcrPrompt::Saving { done: 0, total: 0 }, &["ocr-web-line", "ocr-web-saving-cancel"][..]),
            (error(false), &["ocr-web-retry", "ocr-web-error-details", "ocr-web-error-close"][..]),
            (error(true), &["ocr-web-retry", "ocr-web-error-details", "ocr-web-error-close"][..]),
        ];
        for size in [(360.0, 780.0), (640.0, 700.0), (1280.0, 800.0)] {
            for (prompt, keys) in &cases {
                let rt = layout(prompt.clone(), size);
                let mut seen: Vec<[f32; 4]> = Vec::new();
                for key in *keys {
                    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(*key)).map_or_else(|| panic!("{size:?} {prompt:?}: {key} is laid out"), |e| e.rect);
                    assert!(r[2] > 0.0 && r[3] > 0.0, "{size:?} {prompt:?}: {key} has no size ({r:?})");
                    assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= size.0 + 0.01 && r[1] + r[3] <= size.1 + 0.01, "{size:?} {prompt:?}: {key} ({r:?}) leaves the window");
                    assert!(!seen.iter().any(|o| r[0] < o[0] + o[2] && o[0] < r[0] + r[2] && r[1] < o[1] + o[3] && o[1] < r[1] + r[3]), "{size:?} {prompt:?}: {key} ({r:?}) overlaps another button");
                    seen.push(r);
                }
            }
        }
    }

    /// Both phases of Save searchable PDF (recognising pages and embedding/writing) draw a linear
    /// progress bar whose fill grows with `done`, staying short of full while the file writes.
    #[test]
    fn saving_searchable_pdf_progress_bar_advances_linearly() {
        let ratio = |prompt: WebOcrPrompt| {
            let rt = layout(prompt.clone(), (1280.0, 800.0));
            let els = rt.elements();
            let line = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("ocr-web-line")).unwrap_or_else(|| panic!("{prompt:?}: missing ocr-web-line"));
            let fill = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("ocr-web-fill")).unwrap_or_else(|| panic!("{prompt:?}: missing ocr-web-fill"));
            assert_eq!(line.role, "progressbar");
            assert!(line.rect[2] > 20.0 && line.rect[3] >= 2.0, "{prompt:?}: bad track rect {:?}", line.rect);
            (fill.rect[2] / line.rect[2], line.label.clone().unwrap_or_default())
        };

        let (b0, _) = ratio(WebOcrPrompt::Batch { done: 0, total: 12, saving: true });
        let (b3, bl3) = ratio(WebOcrPrompt::Batch { done: 3, total: 12, saving: true });
        let (b6, _) = ratio(WebOcrPrompt::Batch { done: 6, total: 12, saving: true });
        assert!(b0 < 0.01 && (b3 - 0.25).abs() < 0.02 && (b6 - 0.5).abs() < 0.02, "batch ratios: {b0}, {b3}, {b6}");
        assert_eq!(bl3, t::ocr_web_preparing(3, 12));

        let (s0, sl0) = ratio(WebOcrPrompt::Saving { done: 0, total: 12 });
        let (s3, sl3) = ratio(WebOcrPrompt::Saving { done: 3, total: 12 });
        let (s6, _) = ratio(WebOcrPrompt::Saving { done: 6, total: 12 });
        let (s12, sl12) = ratio(WebOcrPrompt::Saving { done: 12, total: 12 });
        assert!(s0 < 0.01, "s0={s0}");
        assert!((s3 - 3.0 / 13.0).abs() < 0.02, "s3={s3}");
        assert!((s6 - 6.0 / 13.0).abs() < 0.02, "s6={s6}");
        assert!((s12 - 12.0 / 13.0).abs() < 0.02 && s12 < 0.99, "s12={s12}");
        assert_eq!(sl0, t::ocr_web_saving_progress(0, 12));
        assert_eq!(sl3, t::ocr_web_saving_progress(3, 12));
        assert_eq!(sl12, t::ocr_web_saving());
    }

    /// The post-recognition toast keeps its `Save searchable PDF…` button, close button, and
    /// countdown line whole, non-overlapping, and inside the viewport on narrow and wide windows.
    #[test]
    fn recognized_done_pill_keeps_buttons_in_the_window() {
        for can_save in [true, false] {
            for size in [(360.0, 780.0), (640.0, 700.0), (1280.0, 800.0)] {
                let timer = crate::chrome::Countdown::new(std::time::Duration::from_secs(8), rune::time::Instant::now());
                let state = (can_save, size.0, timer);
                let mut rt = Runtime::new(
                    state,
                    |&(can_save, vw, ref timer): &(bool, f32, crate::chrome::Countdown), _| {
                        let k = crate::chrome::kit(false);
                        col().w_full().h_full().justify_end().pb(12.0).child(recognized_done_pill(t::ocr_recognized_done(), timer, can_save, vw, k))
                    },
                    size,
                    Env::new(false, 1.0),
                );
                rt.frame(0.0);
                rt.frame(1.0 / 60.0);
                let keys: &[&str] = if can_save {
                    &["ocr-recognized-save", "ocr-recognized-close"]
                } else {
                    &["ocr-recognized-close"]
                };
                let mut seen: Vec<[f32; 4]> = Vec::new();
                for key in keys {
                    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(*key)).map_or_else(|| panic!("{size:?} can_save={can_save}: {key} not laid out"), |e| e.rect);
                    assert!(r[2] > 0.0 && r[3] > 0.0, "{size:?} {key} empty: {r:?}");
                    assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= size.0 + 0.01 && r[1] + r[3] <= size.1 + 0.01, "{size:?} {key} outside viewport: {r:?}");
                    assert!(!seen.iter().any(|o| r[0] < o[0] + o[2] && o[0] < r[0] + r[2] && r[1] < o[1] + o[3] && o[1] < r[1] + r[3]), "{size:?} {key} overlaps sibling: {r:?}");
                    seen.push(r);
                }
                assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("ocr-recognized-time")), "{size:?}: missing countdown line");
                assert_eq!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("ocr-recognized-save")), can_save);
            }
        }
    }
}
