//! Signing with a certificate (PAdES): Sign ▾ ▸ Sign with certificate… asks for the certificate
//! (a .p12 or .pfx, as authorities issue them) and its password, a reason and a place, and whether
//! the signature shows on the page (then a click says where, with the newest handwritten signature
//! beside the certificate's details if wanted). The signed copy is a new file: the document as
//! saved with one update appended (`reader_ops::edit::pades`), opened in a tab of its own. Unsaved
//! edits must be saved first, since a signature covers the file's bytes.

use crate::app::App;
use reader_i18n::t;
use reader_ops::edit::pades::{self, SignOptions, Signer};
use rune::{Drag, El, FileDialogOptions, Phase, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Field, Kit, SegmentedControl, TextInput};
use std::path::PathBuf;

/// A visible signature's box, in points.
const BOX: [f64; 2] = [210.0, 64.0];
const WIDTH: f32 = 420.0;

#[derive(Default)]
pub struct State {
    pub open: bool,
    /// The certificate file chosen (kept for the next signature).
    cert: Option<PathBuf>,
    password: TextEdit,
    reason: TextEdit,
    location: TextEdit,
    /// Not on the page: an invisible signature.
    hidden: bool,
    /// Without the handwritten signature.
    no_ink: bool,
    /// Waiting for the click that says where it goes.
    pub placing: bool,
    /// The rest of the press that placed it, kept from the pages.
    pressed: bool,
    error: Option<String>,
    /// The identity read from the certificate, between the dialog and the click.
    signer: Option<Box<Signer>>,
}

/// Sign ▾ ▸ Sign with certificate….
pub fn open(s: &mut App) {
    s.edit.sg.menu_open = false;
    s.edit.sg.placing = None;
    let c = &mut s.edit.sg.cert;
    (c.open, c.placing, c.error, c.signer) = (true, false, None, None);
}

fn close(s: &mut App) {
    let c = &mut s.edit.sg.cert;
    (c.open, c.placing, c.signer) = (false, false, None);
    c.password = TextEdit::new("");
}

pub fn reset(s: &mut App) {
    if s.edit.sg.cert.placing {
        close(s);
    }
}

fn choose(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::sign_cert_choose_title().into(), ..Default::default() }.filter(t::sign_cert_filter(), &["p12", "pfx"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        if let Some(p) = paths.into_iter().next() {
            let c = &mut s.edit.sg.cert;
            (c.cert, c.error) = (Some(p), None);
        }
    });
}

/// Sign…: the certificate opened with its password, then a click on the page, or straight on to
/// where the signed copy goes.
fn proceed(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    let why = if tab.edit.untitled {
        Some(t::sign_cert_unsaved())
    } else if tab.edit.dirty() {
        Some(t::sign_cert_save_first())
    } else if s.edit.sg.cert.cert.is_none() {
        Some(t::sign_cert_need_file())
    } else {
        None
    };
    if let Some(w) = why {
        s.edit.sg.cert.error = Some(w.into());
        return;
    }
    let c = &mut s.edit.sg.cert;
    let Some(path) = c.cert.clone() else { return };
    let bytes = crate::files::read(&path);
    crate::files::release(&path);
    let signer = bytes.map_err(|e| e.to_string()).and_then(|b| Signer::from_pkcs12(&b, &c.password.text).map_err(|e| e.to_string()));
    c.password = TextEdit::new("");
    match signer {
        Ok(sg) => c.signer = Some(Box::new(sg)),
        Err(e) => {
            c.error = Some(t::sign_cert_failed(e));
            return;
        }
    }
    if c.hidden {
        c.open = false;
        ask_where(s, tx, None);
    } else {
        (c.open, c.placing) = (false, true);
    }
}

/// The pages while a certificate signature waits to be placed: a press puts its box there, centred
/// on the pointer and kept on the page.
pub fn on_drag(s: &mut App, page: Option<(usize, [f64; 2])>, d: &Drag, tx: &mut Tx) -> bool {
    let c = &mut s.edit.sg.cert;
    if c.pressed {
        c.pressed = d.phase != Phase::Up;
        return true;
    }
    if !c.placing || d.phase != Phase::Down {
        return false;
    }
    let Some((page, pt)) = page else { return true };
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return true };
    let (w, h) = (BOX[0].min(size.w as f64), BOX[1].min(size.h as f64));
    let x = (pt[0] - w / 2.0).clamp(0.0, (size.w as f64 - w).max(0.0));
    let y = (pt[1] - h / 2.0).clamp(0.0, (size.h as f64 - h).max(0.0));
    let c = &mut s.edit.sg.cert;
    (c.placing, c.pressed) = (false, true);
    ask_where(s, tx, Some((page, [x, y, x + w, y + h])));
    true
}

fn ask_where(s: &mut App, tx: &mut Tx, place: Option<(usize, [f64; 4])>) {
    let Some(tab) = s.tab() else { return };
    let src = tab.path.clone();
    let stem = src.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tab.title.clone());
    let options = FileDialogOptions { title: t::sign_cert_save_title().into(), file_name: Some(format!("{stem}-signed.pdf")), directory: src.parent().map(PathBuf::from), ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| finish(s, src, target, place));
}

/// Sign the document's file and write the copy to `target`, then open it.
fn finish(s: &mut App, src: PathBuf, target: crate::files::Target, place: Option<(usize, [f64; 4])>) {
    let fail = |s: &mut App, e: String| {
        let c = &mut s.edit.sg.cert;
        (c.error, c.open, c.signer) = (Some(t::sign_cert_failed(e)), true, None);
    };
    let dest = crate::files::path_of(&target);
    if std::fs::canonicalize(&dest).unwrap_or(dest.clone()) == std::fs::canonicalize(&src).unwrap_or(src.clone()) {
        let c = &mut s.edit.sg.cert;
        (c.error, c.open, c.signer) = (Some(t::sign_cert_same_file().into()), true, None);
        return;
    }
    let Some(signer) = s.edit.sg.cert.signer.take() else { return };
    let ink = (place.is_some() && !s.edit.sg.cert.no_ink).then(|| crate::store::signatures_load(s.dirs.as_ref()).pop().map(|(_, sig)| sig)).flatten();
    let c = &s.edit.sg.cert;
    let field = |e: &TextEdit| Some(e.text.trim().to_string()).filter(|t| !t.is_empty());
    let o = SignOptions { place, reason: field(&c.reason), location: field(&c.location), ink, ..Default::default() };
    let bytes = match crate::files::read(&src) {
        Ok(b) => b,
        Err(e) => return fail(s, e.to_string()),
    };
    crate::files::release(&src);
    let signed = match pades::sign(&bytes, &signer, &o) {
        Ok((out, _)) => out,
        Err(e) => return fail(s, e.to_string()),
    };
    if let Err(e) = crate::files::write(&target, &signed) {
        return fail(s, e);
    }
    close(s);
    s.open_path(dest);
}

/// Whether a certificate signature waits for its click (Esc lets go: `reset`).
pub fn placing(s: &App) -> bool {
    s.edit.sg.cert.placing
}

pub fn hint(s: &App) -> Option<String> {
    s.edit.sg.cert.placing.then(|| t::sign_cert_click_where().to_string())
}

fn input(edit: &TextEdit, key: &str, label: &str, placeholder: &str, pick: fn(&mut App) -> &mut TextEdit, k: &Kit) -> El {
    TextInput::new(edit).label(label).placeholder(placeholder).width(None).on_edit(pick).on_change(|s: &mut App, _tx: &mut Tx| s.edit.sg.cert.error = None).on_submit(proceed).build(k).key(key.to_string())
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let c = &s.edit.sg.cert;
    if !c.open {
        return;
    }
    let name = c.cert.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let file = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(name.clone().unwrap_or_else(|| t::sign_cert_none().into())).font(k.ty.ui).color(if name.is_some() { k.c.text_base } else { k.c.text_muted }).grow(1.0).min_w(0.0))
        .child(Button::new(t::sign_cert_choose()).variant(ButtonVariant::Outline).on_press(choose).build(k).key("cert-choose"));
    let password = TextInput::new(&c.password).secure().label(t::password()).width(None).on_edit(|s: &mut App| &mut s.edit.sg.cert.password).on_change(|s: &mut App, _tx: &mut Tx| s.edit.sg.cert.error = None).on_submit(proceed).build(k).key("cert-password");
    let shown = SegmentedControl::new(&[t::sign_cert_on_page(), t::sign_cert_invisible()], Some(usize::from(c.hidden))).width(Some(WIDTH - 32.0)).label(t::sign_cert_shown()).on_pick(|s: &mut App, i, _tx: &mut Tx| s.edit.sg.cert.hidden = i == 1);
    let mut body = col()
        .w_full()
        .px(16.0)
        .gap(12.0)
        .child(Field::new().label(t::sign_cert_file()).control(file).build(k))
        .child(Field::new().label(t::password()).control(password).build(k))
        .child(Field::new().label(t::sign_cert_reason()).control(input(&c.reason, "cert-reason", t::sign_cert_reason(), t::sign_cert_optional(), |s| &mut s.edit.sg.cert.reason, k)).build(k))
        .child(Field::new().label(t::sign_cert_location()).control(input(&c.location, "cert-location", t::sign_cert_location(), t::sign_cert_optional(), |s| &mut s.edit.sg.cert.location, k)).build(k))
        .child(shown.build(k).key("cert-shown"));
    if !c.hidden && super::sign::has_saved(s) {
        body = body.child(Checkbox::new(!c.no_ink).label(t::sign_cert_with_ink()).on_toggle(|s: &mut App| s.edit.sg.cert.no_ink = !s.edit.sg.cert.no_ink).build(k).key("cert-ink"));
    }
    if let Some(e) = &c.error {
        body = body.child(crate::chrome::inline_error("cert-error", e.clone(), k).w_full());
    }
    let foot = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .justify_end()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("cert-cancel"))
        .child(Button::new(t::sign_cert_sign()).variant(ButtonVariant::Submit).on_press(proceed).build(k).key("cert-sign"));
    Dialog::new("cert-sign", t::sign_cert_title()).close_button(false).description(t::sign_cert_about()).width(WIDTH).fit().open(true).on_close(close).child(body).child(foot).build(k, layer);
}
