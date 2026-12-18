//! The verified version stays in memory. Only its pages are drawn: no scripts,
//! links, form input, history entry, or possibility of saving over the original.
use super::{Outcome, Problem, back, snapshot};
use crate::{app::App, chrome};
use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_i18n::t;
use rune::{Color, El, Key, Pixels, Tx, el, row, text};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Preview, Spinner};
use rune_theme_opencode::icons as ic;
use zeroize::Zeroizing;

pub(super) struct Rendered {
    doc: Document,
    page: usize,
    bitmap: Bitmap,
}

pub(super) struct Page {
    doc: Document,
    index: usize,
    natural: [f32; 2],
    pixels: Pixels,
}

impl From<Rendered> for Page {
    fn from(Rendered { doc, page, bitmap }: Rendered) -> Self {
        let natural = [bitmap.width as f32, bitmap.height as f32];
        let pixels = Pixels::from_rgba(bitmap.width, bitmap.height, bitmap.data);
        Self { doc, index: page, natural, pixels }
    }
}

pub(super) fn open(s: &mut App) {
    let Some(tab) = s.tab() else { return };
    let page = tab.view.current_page(s.viewport);
    let path = tab.path.clone();
    let Some(st) = &mut s.signatures.state else { return };
    let Some(selected) = st.selected().cloned() else { return };
    let doc = st.doc.clone();
    st.work(move || {
        let pdf = snapshot(&doc, &path)?;
        let bytes = selected.signed_version(&pdf).map_err(|_| Problem::Preview)?;
        let password = crate::edit::document::password(&path).map(Zeroizing::new);
        let doc = Document::from_bytes(bytes, password.as_ref().map(|p| p.as_str())).map_err(|_| Problem::Preview)?;
        let page = page.min(doc.page_count().saturating_sub(1));
        render(doc, page)
    });
}

fn render(doc: Document, page: usize) -> Result<Outcome, Problem> {
    let size = doc.page_size(page).map_err(|_| Problem::Preview)?;
    let edge = size.w.max(size.h);
    if !(edge.is_finite() && edge > 0.0) {
        return Err(Problem::Preview);
    }
    // Bound memory for large plans while keeping text legible under zoom.
    let scale = (2400.0 / edge).min(8.0);
    let bitmap = doc.render(&RenderRequest::page(page, scale), &CancelToken::new()).map_err(|_| Problem::Preview)?;
    Ok(Outcome::Page(Rendered { doc, page, bitmap }))
}

fn step(s: &mut App, by: isize) {
    let Some(st) = &mut s.signatures.state else { return };
    let Some(p) = &st.preview else { return };
    let Some(page) = p.index.checked_add_signed(by).filter(|&i| i < p.doc.page_count()) else { return };
    let doc = p.doc.clone();
    st.work(move || render(doc, page));
}

pub(super) fn dialog(s: &App, page: &Page, layer: &mut Vec<El>, size: (f32, f32), insets: rune::ChromeInsets, reduced_motion: bool) {
    let Some(st) = &s.signatures.state else { return };
    let k = chrome::kit(true);
    let n = page.doc.page_count();
    let position = t::mobile_page_of_count(page.index + 1, n);
    let title = format!("{} · {position}", t::signature_version());
    let picture = el().key("signature-page").pixels(&page.pixels).fill(Color::WHITE).label(position).role("img");
    let rtl = reader_i18n::Language::current().rtl();
    let preview = Preview::new(|s: &mut App| &mut s.signatures.zoom, page.natural, picture)
        .label(title.clone())
        .focus_return("signature-view-version")
        .on_close(|s: &mut App, _: &mut Tx| back(s))
        .on_key(move |s, event, _| {
            let by = match event.key {
                Key::Left => {
                    if rtl {
                        1
                    } else {
                        -1
                    }
                }
                Key::Right => {
                    if rtl {
                        -1
                    } else {
                        1
                    }
                }
                Key::PageUp => -1,
                Key::PageDown => 1,
                _ => return false,
            };
            step(s, by);
            true
        })
        .icons(&ic::MINUS, &ic::PLUS)
        .labels(t::zoom_out(), t::image_fit(), t::zoom_in(), t::back())
        .build(&s.signatures.zoom, k, [size.0, size.1], reduced_motion);
    let mut top = row()
        .key("signature-version-tools")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .pl(16.0f32.max(insets.leading + 8.0))
        .pr(16.0f32.max(insets.trailing + 8.0))
        .py(10.0)
        .gap(8.0)
        .center_y()
        .child(Button::new(t::back()).variant(ButtonVariant::Ghost).on_press(back).build(k).key("signature-back"))
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).truncate().min_w(0.0).shrink().grow(1.0));
    if st.job.is_some() {
        top = top.child(Spinner::new().size(14.0).color(chrome::progress(k, k.c.text_muted)).build(k));
    }
    let button = |by, after, label: &'static str| {
        let glyph = if rtl == after { &ic::CHEVRON_LEFT } else { &ic::CHEVRON_RIGHT };
        IconButton::new(glyph).variant(IconButtonVariant::Ghost).label(label).help(label).on_press(move |s: &mut App| step(s, by)).build(k)
    };
    if page.index > 0 {
        top = top.child(button(-1, false, t::previous_page()).key("signature-previous"));
    }
    if page.index + 1 < n {
        top = top.child(button(1, true, t::next_page()).key("signature-next"));
    }
    let mut preview = preview.child(top);
    if st.problem.is_some() {
        preview =
            preview.child(
                chrome::inline_error("signature-page-error", t::signature_preview_failed().to_owned(), k)
                    .fill(k.c.layer_01)
                    .padding(8.0)
                    .pin(Some(16.0), Some(48.0), Some(16.0), None),
            );
    }
    layer.push(el().key("signature-version").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(Color::BLACK.alpha(0.92)).child(preview));
}
