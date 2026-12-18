use super::{Problem, SignatureReport, State, back, check_with, choose_root, close, preview};
use crate::{app::App, chrome};
use reader_i18n::t;
use reader_ops::edit::certificate::Verification;
use rune::{Color, Cursor, El, GrowthSpec, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Spinner};
use rune_theme_opencode::icons as ic;

pub(crate) fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>, size: (f32, f32), insets: rune::ChromeInsets, reduced_motion: bool) {
    let Some(st) = s.signatures.state.as_ref().filter(|st| st.current(s)) else { return };
    if let Some(page) = &st.preview {
        return preview::dialog(s, page, layer, size, insets, reduced_motion);
    }
    let selected = st.selected();
    let close = Button::new(t::close()).variant(ButtonVariant::Submit).on_press(close).build(k).key("signature-close");
    let mut footer = row().w_full().center_y().gap(8.0).flex_wrap();
    let (key, title, mut body) = if let Some(report) = selected {
        footer = footer.child(Button::new(t::back()).variant(ButtonVariant::Ghost).on_press(back).build(k).key("signature-back"));
        if st.certificate {
            ("signature-certificate", t::cert_pick(), certificate(st, &report.verification, k))
        } else {
            ("signature-details", t::signature_details(), details(st, report, k))
        }
    } else {
        ("signatures", t::signatures_title(), list(st, k, size))
    };
    footer = footer.child(el().grow(1.0));
    let busy = st.job.is_some();
    if busy {
        footer = footer.child(Spinner::new().size(14.0).color(chrome::progress(k, k.c.text_muted)).build(k));
    }
    if let Some(problem) = st.problem {
        let words = match problem {
            Problem::Read => t::signature_read_failed(),
            Problem::Changed => t::signature_changed(),
            Problem::Root => t::signature_root_failed(),
            Problem::Preview => t::signature_preview_failed(),
        };
        body = body.child(chrome::inline_error("signature-error", words.to_owned(), k).w_full());
    }
    let mut dialog = Dialog::new(key, title)
        .width(516.0)
        .fit()
        .open(true)
        .close_button(false)
        .on_close(super::close)
        .body_scrollable(true)
        .body_padded(true)
        .child(if busy { body.inert() } else { body })
        .footer(footer.child(close));
    if selected.is_none()
        && let Some(tab) = s.tab()
    {
        dialog = dialog.description(short(&tab.title));
    }
    dialog.build(k, layer);
}

// A field or certificate subject can be arbitrary text. Keep it separate from
// verification statuses, even when it includes line breaks or bidi overrides.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).take(2048).collect()
}

fn short(s: &str) -> String {
    let name = clean(s);
    if name.chars().count() <= 48 {
        name
    } else {
        let left: String = name.chars().take(23).collect();
        let right: String = name.chars().rev().take(23).collect::<Vec<_>>().into_iter().rev().collect();
        format!("{left}…{right}")
    }
}

fn field_name(report: &SignatureReport, i: usize) -> String {
    if report.field.is_empty() { t::sign_signature_n(i + 1) } else { clean(&report.field) }
}

fn list(st: &State, k: &Kit, size: (f32, f32)) -> El {
    let body = col().w_full().gap(8.0);
    if st.reports.is_empty() {
        return if st.problem.is_some() {
            body
        } else {
            let label = if st.job.is_some() { t::signature_checking() } else { t::signature_empty() };
            body.child(text(label).font(k.ty.ui).color(k.c.text_muted).role("status"))
        };
    }
    let dark = k.dark;
    let n = st.reports.len();
    let height = (n as f32 * ROW_HEIGHT).min((size.1 - 180.0).max(ROW_HEIGHT));
    let rows = col().w_full().growth(GrowthSpec::default()).virtual_rows(
        n,
        ROW_HEIGHT,
        |_: &App, i| format!("signature-row-{i}").into(),
        move |s: &App, i| {
            let Some(report) = s.signatures.state.as_ref().and_then(|st| st.reports.get(i)) else { return el() };
            list_row(report, i, chrome::kit(dark))
        },
    );
    body.child(col().key("signature-list").w_full().h(height).scroll(Default::default()).scroll_edge_fade(12.0).child(rows))
}

const ROW_HEIGHT: f32 = 72.0;

fn list_row(report: &SignatureReport, i: usize, k: &Kit) -> El {
    let c = &k.c;
    let v = &report.verification;
    let (status, mark) = integrity(v, k);
    let field = field_name(report, i);
    let signer = clean(v.signer_name().unwrap_or(t::signature_unknown()));
    let coverage = coverage(report);
    let label = format!("{field}, {signer}, {status}, {coverage}");
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .shrink()
        .gap(3.0)
        .child(text(field).font(k.ty.ui_medium).color(c.text_strong).truncate_middle())
        .child(text(signer).font(k.ty.small).color(c.text_muted).truncate_middle())
        .child(text(format!("{status} · {coverage}")).font(k.ty.small_medium).color(c.text_base).truncate());
    k.interactive(
        row()
            .w_full()
            .h(ROW_HEIGHT)
            .gap(10.0)
            .px(8.0)
            .center_y()
            .radius(k.radius.md)
            .child(mark)
            .child(words)
            .child(icon(&ic::CHEVRON_RIGHT, 16.0).color(c.icon_muted).mirror_in_rtl())
            .label(label)
            .role("button")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_press(move |s: &mut App| {
                if let Some(st) = &mut s.signatures.state {
                    st.selected = Some(i);
                }
            }),
    )
}

fn integrity(v: &Verification, k: &Kit) -> (&'static str, El) {
    let (label, glyph, color) = match v.integrity.as_str() {
        "valid" => (t::signature_intact(), &ic::CIRCLE_CHECK, k.c.success.icon),
        "invalid" if v.content_changed() => (t::signature_tampered(), &ic::CIRCLE_EXCLAMATION, k.c.danger.icon),
        "invalid" => (t::signature_invalid(), &ic::CIRCLE_EXCLAMATION, k.c.danger.icon),
        "unsupported" => (t::signature_unsupported(), &ic::WARNING, k.c.warning.icon),
        _ => (t::signature_unknown(), &ic::INFO, k.c.icon_muted),
    };
    (label, icon(glyph, 18.0).color(color).a11y_hidden())
}

fn coverage(r: &SignatureReport) -> &'static str {
    match r.later_revision {
        None => t::signature_coverage_unknown(),
        Some(true) => t::signature_later(),
        Some(false) => t::signature_latest(),
    }
}

fn date(iso: &str) -> String {
    let Some((_, time)) = iso.split_once('T') else { return clean(iso) };
    let date = crate::edit::document::day_text(iso);
    let time = time.strip_suffix('Z').map_or_else(|| clean(time), |t| format!("{} UTC", clean(t)));
    t::date_time(clean(&date), time)
}

fn status(value: &str, k: &Kit) -> (&'static str, Color) {
    let c = &k.c;
    match value {
        "trusted" => (t::signature_trusted(), c.success.fg),
        "untrusted" => (t::signature_untrusted(), c.warning.fg),
        "not_checked" => (t::signature_unchecked(), c.text_muted),
        "absent" => (t::signature_absent(), c.text_muted),
        "valid" => (t::signature_verified(), c.success.fg),
        "invalid" => (t::signature_failed(), c.danger.fg),
        "unsupported" => (t::signature_not_supported(), c.warning.fg),
        _ => (t::signature_unknown(), c.text_muted),
    }
}

fn fact(k: &Kit, label: &'static str, words: impl Into<String>, ink: Color) -> El {
    let value = text(words.into()).font(k.ty.ui_medium).color(ink).dir(rune::Direction::Auto).w_full().wrap_anywhere().selectable(true);
    labelled(k, label, value)
}

fn labelled(k: &Kit, label: &'static str, value: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .child(text(label).font(k.ty.ui).color(k.c.text_muted).w_frac(0.36).wrap_anywhere())
        .child(col().w(0.0).grow(1.0).min_w(0.0).child(value))
}

fn hexadecimal(st: &State, k: &Kit, label: &'static str, value: &str, key: &'static str) -> El {
    let groups = value.as_bytes().chunks(4).map(String::from_utf8_lossy).collect::<Vec<_>>().join(" ");
    let raw = value.to_owned();
    let copied = st.copied == Some(key);
    let help = format!("{} · {label}", if copied { t::about_copied() } else { t::copy() });
    let copy = IconButton::new(if copied { &ic::CHECK } else { &ic::COPY })
        .variant(IconButtonVariant::Ghost)
        .label(help.clone())
        .help(help)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.copy(raw.clone());
            if let Some(st) = &mut s.signatures.state {
                st.copied = Some(key);
            }
        })
        .build(k)
        .key(key);
    let code = text(groups)
        .font(rune::TextStyle { size: 12.0, ..k.ty.mono })
        .color(k.c.text_base)
        .dir(rune::Direction::Ltr)
        .w(0.0)
        .min_w(0.0)
        .grow(1.0)
        .wrap_anywhere()
        .selectable(true);
    labelled(k, label, row().w_full().gap(4.0).child(code).child(copy))
}

fn flag(k: &Kit, label: &'static str, value: Option<bool>) -> El {
    let (words, color) = match value {
        Some(true) => (t::signature_yes(), k.c.text_base),
        Some(false) => (t::signature_no(), k.c.danger.fg),
        None => (t::signature_unknown(), k.c.text_muted),
    };
    fact(k, label, words, color)
}

fn divider(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_muted)
}

fn identity(st: &State, v: &Verification, k: &Kit) -> El {
    let (trust, ink) = status(&v.trust, k);
    let checked = match v.certificate_time_source.as_deref() {
        Some("timestamp") => t::signature_valid_at_timestamp(),
        Some("signing_time") => t::signature_valid_at_signing(),
        _ => t::signature_valid_now(),
    };
    let mut group = col().w_full().gap(8.0).child(fact(k, t::signature_trust(), trust, ink));
    if let Some(root) = &st.root {
        let display = root.file_name().unwrap_or_default().to_string_lossy().into_owned();
        group = group.child(
            row()
                .key("signature-root-file")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&ic::FILE_DOCUMENT, 14.0).color(k.c.icon_muted))
                .child(
                    text(display)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .truncate_middle()
                        .min_w(0.0)
                        .shrink()
                        .help(root.display().to_string()),
                )
                .child(
                    Button::new(t::clear())
                        .variant(ButtonVariant::Ghost)
                        .on_press(|s: &mut App| check_with(s, None))
                        .build(k)
                        .key("signature-clear"),
                ),
        );
    }
    group.child(flag(k, checked, v.certificate_valid)).child(flag(k, t::signature_permitted(), v.certificate_usage))
}

fn details(st: &State, report: &SignatureReport, k: &Kit) -> El {
    let v = &report.verification;
    let c = &k.c;
    let (status_text, mark) = integrity(v, k);
    let heading = row().w_full().gap(8.0).center_y().child(mark).child(
        col()
            .gap(3.0)
            .shrink()
            .min_w(0.0)
            .child(text(status_text).font(k.ty.ui_medium).color(c.text_strong).wrap())
            .child(text(coverage(report)).font(k.ty.small).color(c.text_muted).wrap()),
    );
    let source = match v.signing_time_source.as_deref() {
        Some("pdf") => t::signature_pdf_time(),
        Some("cms") => t::signature_cms_time(),
        _ => t::signature_time(),
    };
    let mut signed = col()
        .w_full()
        .gap(8.0)
        .child(fact(k, t::cert_field(), field_name(report, st.selected.unwrap_or_default()), c.text_base))
        .child(fact(k, t::signature_signer(), clean(v.signer_name().unwrap_or(t::signature_unknown())), c.text_base))
        .child(fact(k, source, v.signing_time.as_deref().map(date).unwrap_or_else(|| t::signature_unknown().to_owned()), c.text_base));
    for (label, value) in
        [(t::signature_reason(), &report.reason), (t::signature_location(), &report.location), (t::signature_contact(), &report.contact)]
    {
        if let Some(words) = value.as_ref().filter(|s| !s.is_empty()) {
            signed = signed.child(fact(k, label, clean(words), c.text_base));
        }
    }
    let mut signer = identity(st, v, k);
    if let Some(cert) = &v.certificate {
        signer = signer.child(fact(k, t::signature_end(), date(&cert.not_after), c.text_base));
    }
    let (label, ink) = status(&v.timestamp, k);
    let mut stamp = col().w_full().gap(8.0).child(fact(k, t::signature_timestamp(), label, ink));
    if v.timestamp == "valid"
        && let Some(when) = &v.timestamp_time
    {
        stamp = stamp.child(fact(k, t::signature_verified_time(), date(when), c.text_base));
    }
    if let Some(provider) = &v.timestamp_provider {
        stamp = stamp.child(fact(k, t::signature_provider(), clean(provider), c.text_base));
    }
    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(heading)
        .child(divider(k))
        .child(signed)
        .child(divider(k))
        .child(signer)
        .child(divider(k))
        .child(stamp);
    if v.certificate.is_some() || (v.integrity == "valid" && report.signed_bytes.is_some()) {
        let mut actions = row().w_full().flex_wrap().gap(8.0);
        if v.certificate.is_some() {
            actions = actions.child(
                Button::new(t::signature_view_cert())
                    .variant(ButtonVariant::Outline)
                    .on_press(|s: &mut App| {
                        if let Some(st) = &mut s.signatures.state {
                            st.certificate = true;
                            st.problem = None;
                        }
                    })
                    .build(k)
                    .key("signature-view-cert"),
            );
        }
        if v.integrity == "valid" && report.signed_bytes.is_some() {
            actions = actions.child(
                Button::new(t::signature_view_version())
                    .variant(ButtonVariant::Outline)
                    .on_press(preview::open)
                    .build(k)
                    .key("signature-view-version"),
            );
        }
        body = body.child(actions);
    }
    body
}

fn certificate(st: &State, v: &Verification, k: &Kit) -> El {
    let Some(cert) = &v.certificate else { return el() };
    let c = &k.c;
    let mut group = col().w_full().gap(8.0);
    for (label, value) in [
        (t::meta_subject(), clean(&cert.subject)),
        (t::signature_issuer(), clean(&cert.issuer)),
        (t::signature_start(), date(&cert.not_before)),
        (t::signature_end(), date(&cert.not_after)),
    ] {
        group = group.child(fact(k, label, value, c.text_base));
    }
    group = group.child(hexadecimal(st, k, t::signature_serial(), &cert.serial, "signature-copy-serial"));
    if let Some(fingerprint) = &v.fingerprint {
        group = group.child(hexadecimal(st, k, t::signature_fingerprint(), fingerprint, "signature-copy-fingerprint"));
    }
    let trust = identity(st, v, k).child(fact(k, t::signature_revocation(), t::signature_unchecked(), c.text_muted));
    let choose = Button::new(t::signature_root())
        .variant(ButtonVariant::Outline)
        .icon(&ic::FOLDER)
        .on_press(choose_root)
        .build(k)
        .key("signature-root");
    let mut body = col().w_full().gap(12.0).child(group).child(divider(k)).child(trust).child(
        col()
            .w_full()
            .gap(6.0)
            .child(row().child(choose))
            .child(text(t::signature_root_hint()).font(k.ty.small).color(c.text_muted).wrap().w_full()),
    );
    if !v.chain.is_empty() {
        let items =
            v.chain.iter().map(|name| text(clean(name)).font(k.ty.small).color(c.text_base).wrap_anywhere().w_full().selectable(true));
        body = body
            .child(divider(k))
            .child(col().w_full().gap(6.0).child(text(t::signature_embedded()).font(k.ty.ui_medium).color(c.text_strong)).children(items));
    }
    body
}
