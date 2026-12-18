//! Certificate signing is a save of a separate copy. The visual signature picker shares
//! the normal placement gesture, but never commits an unsigned stamp to the editor.
use super::{fit, library, open_create, paper_box};
use crate::app::App;
use reader_i18n::t;
use reader_ops::edit::certificate::{self, Identity, Options, Placement, Source, TimestampServer};
use rune::{El, FileDialogOptions, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Field, Kit, SegmentedControl, Select, SelectAppearance, TextInput};
use rune_theme_opencode::icons as ic;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver},
};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct State {
    tab: Option<u64>,
    source: usize,
    file: Option<PathBuf>,
    secret: TextEdit,
    choices: Vec<Choice>,
    identity: usize,
    fields: Vec<String>,
    field: usize,
    pub(super) artwork: usize,
    pub(super) placing: bool,
    pub(super) placed: Option<(usize, [f64; 4])>,
    url: TextEdit,
    root: Option<PathBuf>,
    menu: Option<&'static str>,
    error: Option<String>,
    missing_pin: bool,
    invalid_url: bool,
    job: Option<Receiver<Result<Outcome, String>>>,
}

struct Choice {
    name: String,
    needs_pin: bool,
    details: String,
    fingerprint: String,
    key: Arc<Mutex<Identity>>,
}

enum Outcome {
    Loaded(Vec<Choice>, Vec<String>),
    Signed(PathBuf),
}

impl State {
    pub(super) fn active(&self) -> bool {
        self.tab.is_some()
    }

    fn clear_secret(&mut self) {
        self.secret.text.zeroize();
        self.secret = TextEdit::default();
    }

    fn needs_position(&self) -> bool {
        self.field == 0 && self.artwork > 0 && self.placed.is_none()
    }

    fn work(&mut self, job: impl FnOnce() -> Result<Outcome, String> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        self.menu = None;
        self.error = None;
        if let Err(e) = crate::background::spawn("sign", move || {
            let _ = tx.send(job());
            crate::boot::wake();
        }) {
            self.job = None;
            self.error = Some(t::cert_failure(e));
        }
    }
}

pub(crate) fn open(s: &mut App) {
    if s.edit.sg.cert.active() || !super::super::commit_typing(s) {
        return;
    }
    super::super::markup::set_tool(s, super::Tool::Select);
    if super::super::editor(s).is_none() {
        return;
    }
    library(s);
    s.edit.sg.cert.tab = s.tab().map(|t| t.id);
}

pub(super) fn close(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() && !st.choices.is_empty() {
        return;
    }
    st.clear_secret();
    *st = State::default();
}

pub(super) fn placed(s: &mut App, page: usize, rect: [f64; 4]) {
    let st = &mut s.edit.sg.cert;
    st.placing = false;
    st.placed = Some((page, rect));
}

pub(super) fn poll(s: &mut App) -> bool {
    let tab = s.tab().map(|t| t.id);
    let st = &mut s.edit.sg.cert;
    if st.active() && st.tab != tab && st.job.is_none() {
        if st.placing {
            s.edit.sg.placing = None;
        }
        close(s);
        return true;
    }
    let Some(job) = &st.job else { return false };
    let result = match job.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return false,
        Err(e) => Err(e.to_string()),
    };
    st.job = None;
    match result {
        Ok(Outcome::Loaded(choices, fields)) => {
            st.choices = choices;
            st.fields = fields;
            st.clear_secret();
        }
        Ok(Outcome::Signed(path)) => {
            close(s);
            s.open_path(path);
        }
        Err(e) => {
            st.error = Some(if st.source == 0 && st.choices.is_empty() { t::cert_open_failed().to_owned() } else { t::cert_failure(e) });
        }
    }
    true
}

fn selected_file(k: &Kit, path: &Path, pick: fn(&mut App, &mut Tx)) -> El {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let choose = t::stamps_choose_file();
    let font = k.ty.ui;
    Button::new(format!("{choose} {name}"))
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Large)
        .icon(&ic::FILE_DOCUMENT)
        .label_with(move |_, ink| {
            text(name).font(font).color(ink).dir(rune::Direction::Ltr).truncate_middle().grow(1.0).shrink().min_w(0.0)
        })
        .trailing(text(choose).font(k.ty.small_medium).color(k.c.text_muted))
        .help(path.display().to_string())
        .on_press(pick)
        .build(k)
}

fn pick_root(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::cert_root().into(), ..Default::default() }.filter("PEM", &["pem", "crt"]);
    crate::files::ask_open(tx, options, |s, paths, _| {
        if let Some(path) = paths.into_iter().next() {
            s.edit.sg.cert.root = Some(path);
            s.edit.sg.cert.error = None;
        }
    });
}

fn pick_file(s: &mut App, tx: &mut Tx) {
    let kind = s.edit.sg.cert.source;
    let options = FileDialogOptions { title: t::cert_title().into(), ..Default::default() };
    let options = if kind == 0 { options.filter("PKCS#12", &["p12", "pfx"]) } else { options.filter("PKCS#11", &["dll", "so", "dylib"]) };
    crate::files::ask_open(tx, options, move |s, paths, tx| {
        let st = &mut s.edit.sg.cert;
        if st.active()
            && st.source == kind
            && let Some(path) = paths.into_iter().next()
        {
            st.file = Some(path);
            st.error = None;
            st.clear_secret();
            if kind == 0 {
                tx.focus_when_shown("cert-secret", false);
            }
        }
    });
}

fn load(s: &mut App, tx: &mut Tx) {
    let Some(doc) = s.tab().and_then(|t| t.edit.editor.as_ref()).map(|ed| ed.doc.clone()) else { return };
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() {
        return;
    }
    let source = match (st.source, st.file.clone()) {
        (0, Some(path)) => Source::Pkcs12(path),
        (1, Some(path)) => Source::Pkcs11(path),
        #[cfg(any(windows, target_os = "macos"))]
        (2, _) => Source::System,
        _ => return pick_file(s, tx),
    };
    let pw = Zeroizing::new(st.secret.text.clone());
    st.clear_secret();
    st.work(move || {
        let ids = source.identities(&pw).map_err(|e| e.to_string())?;
        let choices = ids
            .into_iter()
            .map(|id| {
                let name = match &id.token {
                    Some(token) => format!("{} · {token}", id.display_name()),
                    None => id.display_name(),
                };
                Choice {
                    name: format!("{name} · {}", &id.fingerprint[..12]),
                    needs_pin: id.needs_pin,
                    details: t::cert_issuer(id.issuer_name(), &id.expires[..10]),
                    fingerprint: id.fingerprint.clone(),
                    key: Arc::new(Mutex::new(id)),
                }
            })
            .collect();
        Ok(Outcome::Loaded(choices, certificate::unsigned_fields(&doc)))
    });
}

fn back(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    st.clear_secret();
    st.choices.clear();
    st.missing_pin = false;
    st.invalid_url = false;
    st.identity = 0;
    st.field = 0;
    st.menu = None;
    st.error = None;
}

fn save(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    let id = tab.id;
    let st = &s.edit.sg.cert;
    if st.tab != Some(id) || st.job.is_some() {
        return;
    }
    if st.needs_position() {
        s.edit.sg.placing = Some(st.artwork - 1);
        s.edit.sg.cert.placing = true;
        return;
    }
    let url = st.url.text.trim();
    if !url.is_empty() && !TimestampServer::valid_url(url) {
        s.edit.sg.cert.invalid_url = true;
        tx.focus_when_shown("cert-url", false);
        return;
    }
    if st.choices.get(st.identity).is_some_and(|choice| choice.needs_pin) && st.secret.text.is_empty() {
        s.edit.sg.cert.missing_pin = true;
        tx.focus_when_shown("cert-secret", false);
        return;
    }
    let stem = tab.path.file_stem().unwrap_or_default().to_string_lossy();
    let options = FileDialogOptions { title: t::cert_title().into(), file_name: Some(t::cert_filename(stem)), ..Default::default() }
        .filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s, path, _| {
        let Some(tab) = s.tab().filter(|t| t.id == id) else { return };
        let Some(doc) = tab.edit.editor.as_ref().map(|ed| ed.doc.clone()) else { return };
        let sg = &mut s.edit.sg;
        let st = &mut sg.cert;
        if st.tab != Some(id) || st.job.is_some() {
            return;
        }
        let Some(choice) = st.choices.get(st.identity) else { return };
        let key = choice.key.clone();
        let sig = st.artwork.checked_sub(1).and_then(|i| sg.library.as_ref()?.get(i)).map(|a| a.sig.clone());
        let placement = if st.field > 0 {
            Placement::Field(st.fields[st.field - 1].clone())
        } else if let Some((page, rect)) = st.placed {
            Placement::New { page, rect }
        } else {
            Placement::Invisible
        };
        let pin = Zeroizing::new(st.secret.text.clone());
        st.clear_secret();
        let url = st.url.text.trim().to_owned();
        let root = st.root.clone();
        st.work(move || {
            let timestamp =
                (!url.is_empty()).then(|| TimestampServer::new(&url, root.as_deref())).transpose().map_err(|e| e.to_string())?;
            let identity = key.lock().map_err(|e| e.to_string())?;
            let pin = (!pin.is_empty()).then_some(pin.as_str());
            let options = Options { identity: &identity, pin, timestamp: timestamp.as_ref(), placement, appearance: sig.as_ref() };
            certificate::sign_copy(doc, &path, options).map_err(|e| e.to_string())?;
            Ok(Outcome::Signed(path))
        });
    });
}

fn secret(st: &State, k: &Kit, label: &'static str, submit: fn(&mut App, &mut Tx)) -> El {
    let input = TextInput::new(&st.secret)
        .secure()
        .invalid(st.missing_pin || (st.source == 0 && st.error.is_some() && st.choices.is_empty()))
        .label(label)
        .width(None)
        .on_edit(|s: &mut App| &mut s.edit.sg.cert.secret)
        .on_change(|s: &mut App, _: &mut Tx| {
            s.edit.sg.cert.error = None;
            s.edit.sg.cert.missing_pin = false;
        })
        .on_submit(submit);
    Field::new().label(label).control(input.build(k).key("cert-secret")).build(k).key("cert-credentials")
}

fn hint(words: impl Into<String>, k: &Kit) -> El {
    text(words.into()).font(k.ty.small).color(k.c.text_muted).wrap().w_full()
}

fn source(st: &State, k: &Kit) -> El {
    let names = [
        t::cert_file(),
        t::cert_card(),
        #[cfg(windows)]
        "Windows",
        #[cfg(target_os = "macos")]
        "Keychain",
    ];
    let pick =
        SegmentedControl::new(&names, Some(st.source)).width(Some(448.0)).label(t::cert_source()).on_pick(|s: &mut App, i, _: &mut Tx| {
            let st = &mut s.edit.sg.cert;
            if st.source != i {
                st.source = i;
                st.error = None;
                st.file = None;
                st.clear_secret();
            }
        });
    let mut body = col().key("cert-source-body").w_full().gap(12.0).child(pick.build(k).key("cert-source"));
    if st.source == 1 {
        body = body.child(hint(t::cert_module(), k).key("cert-module"));
    }
    if let Some(path) = &st.file {
        body = body.child(selected_file(k, path, pick_file).w_full().key("cert-file"));
        if st.source == 0 {
            body = body.child(secret(st, k, t::password(), load));
        }
    }
    body
}

struct Picker {
    key: &'static str,
    label: &'static str,
    values: Vec<String>,
    index: usize,
}

impl Picker {
    fn build(self, st: &State, k: &Kit, layer: &mut Vec<El>, choose: fn(&mut App, usize)) -> El {
        let Self { key, label, values, index } = self;
        let select = Select::new(key, &values)
            .appearance(SelectAppearance::Field)
            .width(448.0)
            .label(label)
            .current(values.get(index).map(String::as_str))
            .open(st.menu == Some(key))
            .on_toggle(move |s: &mut App| {
                let st = &mut s.edit.sg.cert;
                st.menu = (st.menu != Some(key)).then_some(key);
            })
            .on_close(move |s: &mut App| {
                if s.edit.sg.cert.menu == Some(key) {
                    s.edit.sg.cert.menu = None;
                }
            })
            .on_choose(move |s: &mut App, v: &str, _: &mut Tx| {
                s.edit.sg.cert.menu = None;
                s.edit.sg.cert.error = None;
                if let Some(i) = values.iter().position(|x| x == v) {
                    choose(s, i);
                }
            });
        Field::new().label(label).control(select.build(k, layer)).build(k).key(format!("{key}-row"))
    }
}

fn details(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.sg.cert;
    let picker =
        Picker { key: "cert-id", label: t::cert_pick(), values: st.choices.iter().map(|c| c.name.clone()).collect(), index: st.identity };
    let id = &st.choices[st.identity];
    let identity = picker.build(st, k, layer, |s, i| {
        s.edit.sg.cert.identity = i;
        s.edit.sg.cert.missing_pin = false;
        s.edit.sg.cert.clear_secret();
    });
    let mut body =
        col().key("cert-details-body").w_full().gap(12.0).child(
            col().key("cert-holder").w_full().gap(4.0).child(identity).child(hint(id.details.clone(), k).help(id.fingerprint.clone())),
        );
    if id.needs_pin {
        body = body.child(secret(st, k, t::cert_pin(), save));
        if st.missing_pin {
            body = body.child(crate::chrome::inline_error("cert-pin-error", t::cert_pin_needed().to_owned(), k).w_full());
        }
    }
    if !st.fields.is_empty() {
        let values = std::iter::once(t::cert_new().to_owned()).chain(st.fields.iter().cloned()).collect();
        let picker = Picker { key: "cert-field", label: t::cert_field(), values, index: st.field };
        body = body.child(picker.build(st, k, layer, |s, i| {
            s.edit.sg.cert.field = i;
            s.edit.sg.cert.placed = None;
        }));
    }
    let saved = s.edit.sg.library.as_deref().unwrap_or_default();
    let mut values = vec![t::cert_hidden().to_owned()];
    values.extend((1..=saved.len()).map(t::sign_signature_n));
    values.push(t::sign_create().to_owned());
    let picker = Picker { key: "cert-art", label: t::mobile_appearance(), values, index: st.artwork };
    body = body.child(picker.build(st, k, layer, |s, i| {
        if i > library(s).len() {
            open_create(s);
        } else {
            s.edit.sg.cert.artwork = i;
            s.edit.sg.cert.placed = None;
        }
    }));
    if let Some(thumb) = st.artwork.checked_sub(1).and_then(|i| saved.get(i)).and_then(|s| s.thumb.as_ref()) {
        let [w, h] = fit(thumb, [200.0, 36.0]);
        let mut preview = row().key("cert-appearance-preview").w_full().center_y().gap(8.0).child(
            paper_box("cert-preview", k).size(216.0, 48.0).center().child(el().size(w, h).pixels(&thumb.0).label(t::stamp_preview())),
        );
        if let Some((page, _)) = st.placed {
            preview = preview.child(text(t::page_n(page + 1)).font(k.ty.small).color(k.c.text_muted)).child(
                Button::new(t::sign_place())
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.edit.sg.cert.placed = None)
                    .build(k)
                    .key("cert-move"),
            );
        }
        body = body.child(preview);
    }
    let input = TextInput::new(&st.url)
        .invalid(st.invalid_url)
        .label(t::cert_time())
        .width(None)
        .on_edit(|s: &mut App| &mut s.edit.sg.cert.url)
        .on_change(|s: &mut App, _: &mut Tx| {
            s.edit.sg.cert.error = None;
            s.edit.sg.cert.invalid_url = false;
            s.edit.sg.cert.root = None;
        });
    body = body.child(Field::new().label(t::cert_time()).control(input.build(k).key("cert-url")).build(k).key("cert-timestamp"));
    if st.invalid_url {
        body = body.child(crate::chrome::inline_error("cert-url-error", t::cert_bad_url().to_owned(), k).w_full());
    } else if !st.url.text.trim().is_empty() {
        let mut root = row().key("cert-authority").w_full().gap(8.0).center_y();
        if let Some(path) = &st.root {
            root = root.child(selected_file(k, path, pick_root).grow(1.0).shrink().min_w(0.0).key("cert-root")).child(
                Button::new(t::clear())
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.edit.sg.cert.root = None)
                    .build(k)
                    .key("cert-root-clear"),
            );
        } else {
            root = root.child(
                Button::new(t::cert_root()).variant(ButtonVariant::Outline).icon(&ic::FOLDER).on_press(pick_root).build(k).key("cert-root"),
            );
        }
        body = body.child(root);
    }
    body
}

pub(super) fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.sg.cert;
    let Some(tab) = s.tab().filter(|t| st.tab == Some(t.id)) else { return };
    if st.placing || s.edit.sg.create.is_some() {
        return;
    }
    let ready = !st.choices.is_empty();
    let busy = st.job.is_some();
    let mut body = if ready { details(s, k, layer) } else { source(st, k) };
    if let Some(e) = &st.error {
        body = body.child(crate::chrome::inline_error("cert-error", e.clone(), k).w_full());
    }
    let mut actions = row().w_full().gap(8.0).center_y();
    if ready && !busy {
        actions = actions.child(Button::new(t::back()).variant(ButtonVariant::Ghost).on_press(back).build(k).key("cert-back"));
    }
    actions = actions.child(el().grow(1.0));
    if !busy || !ready {
        actions = actions.child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("cert-cancel"));
    }
    let (label, act): (_, fn(&mut App, &mut Tx)) = if ready {
        (if st.needs_position() { t::sign_place() } else { t::cert_save() }, save)
    } else {
        (if st.source != 2 && st.file.is_none() { t::stamps_choose_file() } else { t::scan_continue() }, load)
    };
    actions = actions.child(crate::chrome::busy_button(label, busy, ButtonVariant::Submit, k).on_press(act).build(k).key("cert-ok"));
    Dialog::new("certificate", t::cert_title())
        .description(t::cert_about(&tab.title))
        .width(480.0)
        .fit()
        .open(true)
        .close_button(false)
        .close_disabled(busy && ready)
        .on_close(close)
        .body_scrollable(true)
        .child(if busy { body.inert() } else { body }.px(16.0).pb(12.0))
        .footer(actions)
        .build(k, layer);
}
