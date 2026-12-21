//! Browser certificate dialogs. Picked keys live only in this dialog; the signed
//! bytes go straight to a new save handle, never through the document's provider.
use crate::{app::App, chrome, edit, files};
use reader_core::Document;
use reader_i18n::t;
use reader_ops::edit::{
    self as ops,
    certificate::{self, Identity, Options, Placement, SignatureReport, Trust},
};
use rune::{El, FileDialogOptions, FileHandle, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Field, Kit, SegmentedControl, Select, SelectAppearance, SelectOption, TextInput};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
};
use zeroize::{Zeroize, Zeroizing};

// Share the native inspection screens, including the read-only signed revision.
#[path = "signatures/preview.rs"]
mod preview;
#[path = "signatures/view.rs"]
mod view;

#[derive(Default)]
pub(crate) struct Viewer {
    state: Option<State>,
    zoom: rune_kit::ImageZoom,
    form: Form,
}

struct State {
    tab: u64,
    revision: u64,
    doc: Document,
    session: Arc<()>,
    signing: bool,
    reports: Vec<SignatureReport>,
    root: Option<PathBuf>,
    selected: Option<usize>,
    certificate: bool,
    copied: Option<&'static str>,
    preview: Option<preview::Page>,
    problem: Option<Problem>,
    job: Option<Receiver<Result<Outcome, Problem>>>,
}

#[derive(Default)]
struct Form {
    pem: bool,
    file: Option<Picked>,
    key: Option<Picked>,
    secret: TextEdit,
    choices: Vec<Choice>,
    identity: usize,
    can_certify: bool,
    certify: Option<u8>,
    fields: Vec<String>,
    field: usize,
    details: bool,
    reason: TextEdit,
    location: TextEdit,
    menu: Option<Menu>,
    error: Option<String>,
}

impl Drop for Form {
    fn drop(&mut self) {
        self.secret.text.zeroize();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Identity,
    Purpose,
    Field,
}

struct Choice {
    label: String,
    issuer: String,
    fingerprint: String,
    key: Arc<Mutex<Identity>>,
}

struct Picked {
    name: String,
    bytes: Arc<Zeroizing<Vec<u8>>>,
}

#[derive(Clone, Copy)]
enum Input {
    Archive,
    Certificates,
    Key,
    Root,
}

enum Outcome {
    Reports(Vec<SignatureReport>, Option<PathBuf>),
    Page(preview::Page),
    Picked(Input, Picked),
    Loaded { choices: Vec<Choice>, fields: Vec<String>, can_certify: bool },
    Signed(FileHandle, Vec<u8>),
    Failure(String),
}

#[derive(Clone, Copy)]
enum Problem {
    Changed,
    Read,
    Root,
    Preview,
}

impl State {
    fn current(&self, s: &App) -> bool {
        s.tab()
            .is_some_and(|t| t.id == self.tab && t.edit.rev() == self.revision && t.doc.as_ref().is_some_and(|d| d.id() == self.doc.id()))
    }

    fn selected(&self) -> Option<&SignatureReport> {
        self.reports.get(self.selected?)
    }

    fn work(&mut self, job: impl FnOnce() -> Result<Outcome, Problem> + Send + 'static) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        self.problem = None;
        let session = Arc::downgrade(&self.session);
        if crate::background::spawn("web-signatures", move || {
            if session.upgrade().is_some() {
                let _ = tx.send(job());
                crate::boot::wake();
            }
        })
        .is_err()
        {
            self.job = None;
            self.problem = Some(Problem::Read);
        }
    }
}

pub(crate) fn active(s: &App) -> bool {
    s.signatures.state.as_ref().is_some_and(|st| st.current(s))
}

pub(crate) fn close(s: &mut App) {
    *s.signatures = Viewer::default();
}

pub(crate) fn sign(s: &mut App) {
    begin(s, true);
}

pub(crate) fn open(s: &mut App) {
    begin(s, false);
}

fn begin(s: &mut App, signing: bool) {
    edit::sign::reset(s);
    if active(s) || !edit::commit_typing(s) {
        return;
    }
    close(s);
    if signing {
        edit::markup::set_tool(s, edit::markup::Tool::Select);
        if edit::editor(s).is_none() {
            return;
        }
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    let changed = !signing && tab.edit.dirty();
    s.signatures.state = Some(State {
        tab: tab.id,
        revision: tab.edit.rev(),
        doc,
        session: Arc::new(()),
        signing,
        reports: Vec::new(),
        root: None,
        selected: None,
        certificate: false,
        copied: None,
        preview: None,
        problem: changed.then_some(Problem::Changed),
        job: None,
    });
    if !signing && !changed {
        check_with(s, None);
    }
}

pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some(st) = s.signatures.state.as_ref() else { return false };
    if !st.current(s) {
        close(s);
        return true;
    }
    let moving = st.preview.is_some() && s.signatures.zoom.poll(tx.clock(), tx);
    let Some(rx) = &st.job else { return moving };
    let result = match rx.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return moving,
        Err(mpsc::TryRecvError::Disconnected) => Err(Problem::Read),
    };
    let Some(st) = &mut s.signatures.state else { return false };
    st.job = None;
    let form = &mut s.signatures.form;
    match result {
        Ok(Outcome::Reports(reports, root)) => {
            st.reports = reports;
            st.root = root;
        }
        Ok(Outcome::Page(rendered)) => {
            st.preview = Some(rendered);
            s.signatures.zoom.reset();
            tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
        }
        Ok(Outcome::Picked(Input::Root, root)) => check_with(s, Some(root)),
        Ok(Outcome::Picked(kind, file)) => {
            if matches!(kind, Input::Key) {
                form.key = Some(file);
            } else {
                form.file = Some(file);
                form.key = None;
                form.secret.text.zeroize();
                form.secret = TextEdit::default();
            }
            tx.focus_when_shown("web-sign-password", false);
        }
        Ok(Outcome::Loaded { choices, fields, can_certify }) => {
            *form = Form::default();
            form.choices = choices;
            form.fields = fields;
            form.can_certify = can_certify;
        }
        Ok(Outcome::Signed(target, bytes)) => {
            close(s);
            let name = target.name().to_owned();
            files::write_target(&target, bytes, move |s, result| {
                if let Err(e) = result {
                    s.edit.error = Some(t::cant_save(name, e));
                }
            });
        }
        Ok(Outcome::Failure(message)) => form.error = Some(message),
        Err(problem) => st.problem = Some(problem),
    }
    true
}

fn snapshot(doc: &Document, path: &Path) -> Result<ops::EditDoc, Problem> {
    let password = edit::document::password(path).map(Zeroizing::new);
    let pdf = doc.engine_file().ok_or(Problem::Read)?;
    ops::open_engine(pdf, password.as_ref().map(|pw| pw.as_str()), None).map_err(|_| Problem::Read)
}

fn check_with(s: &mut App, root: Option<Picked>) {
    if !active(s) {
        return;
    }
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let Some(st) = &mut s.signatures.state else { return };
    let doc = st.doc.clone();
    st.work(move || {
        let (trust, name) = match root {
            Some(file) => (Trust::from_der(&file.bytes).map_err(|_| Problem::Root)?, Some(PathBuf::from(file.name))),
            None => (Trust::default(), None),
        };
        let pdf = snapshot(&doc, &path)?;
        let reports = certificate::verify(&pdf, &trust).map_err(|_| Problem::Read)?;
        Ok(Outcome::Reports(reports, name))
    });
}

fn back(s: &mut App) {
    let Some(st) = &mut s.signatures.state else { return };
    st.problem = None;
    st.copied = None;
    st.job = None;
    if st.preview.take().is_some() {
        return;
    }
    if st.certificate {
        st.certificate = false;
    } else {
        st.selected = None;
    }
}

fn choose_root(s: &mut App, tx: &mut Tx) {
    pick(s, tx, Input::Root);
}

fn pick(s: &mut App, tx: &mut Tx, kind: Input) {
    let Some(st) = &s.signatures.state else { return };
    let session = Arc::downgrade(&st.session);
    let (label, extensions): (_, &[&str]) = match kind {
        Input::Archive => (t::cert_file(), &["p12", "pfx"]),
        Input::Certificates => (t::cert_pick(), &["pem", "crt", "cer", "der"]),
        Input::Key => (t::web_sign_key(), &["key", "pem", "der", "p8"]),
        Input::Root => (t::signature_root(), &["pem", "crt", "cer", "der"]),
    };
    let options = FileDialogOptions { title: label.into(), ..Default::default() }.filter(label, extensions);
    tx.pick_file(options, move |s: &mut App, result, _| {
        if session.upgrade().is_none() || !active(s) {
            return;
        }
        let Some(st) = &mut s.signatures.state else { return };
        if st.job.is_some() {
            return;
        }
        let handle = match result {
            Ok(Some(handle)) => handle,
            Ok(None) => return,
            Err(_) => {
                st.problem = Some(if st.signing { Problem::Read } else { Problem::Root });
                return;
            }
        };
        // Avoid the document cache even transiently. Read at most the signing
        // backend's 16 MiB limit plus one byte to distinguish a truncated input.
        const LIMIT: usize = 16 << 20;
        let name = handle.name().to_owned();
        let (done, rx) = mpsc::channel();
        st.problem = None;
        st.job = Some(rx);
        s.signatures.form.error = None;
        let finish = move |read: std::io::Result<Vec<u8>>| {
            let outcome = match read.map(Zeroizing::new) {
                Ok(bytes) if bytes.len() <= LIMIT => Ok(Outcome::Picked(kind, Picked { name, bytes: Arc::new(bytes) })),
                _ if matches!(kind, Input::Root) => Err(Problem::Root),
                _ => Ok(Outcome::Failure(t::cert_open_failed().into())),
            };
            let _ = done.send(outcome);
            crate::boot::wake();
        };
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(async move { finish(handle.read_range(0, LIMIT + 1).await) });
        #[cfg(not(target_arch = "wasm32"))]
        finish(handle.read_range_bytes(0, LIMIT + 1));
    });
}

fn load(s: &mut App, tx: &mut Tx) {
    if !active(s) {
        return;
    }
    let pem = s.signatures.form.pem;
    let Some(file) = &s.signatures.form.file else {
        return pick(s, tx, if pem { Input::Certificates } else { Input::Archive });
    };
    let Some(doc) = s.tab().and_then(|t| t.edit.editor.as_ref()).map(|ed| ed.doc.clone()) else { return };
    let bytes = file.bytes.clone();
    let form = &mut s.signatures.form;
    let Some(st) = &mut s.signatures.state else { return };
    let key = form.key.as_ref().map(|f| f.bytes.clone());
    let password = Zeroizing::new(form.secret.text.clone());
    form.error = None;
    st.work(move || {
        let ids = if pem {
            Identity::from_pem(&bytes, key.as_ref().map(|b| b.as_slice()), &password)
        } else {
            Identity::from_pkcs12(&bytes, &password)
        };
        let ids = match ids {
            Ok(ids) if !ids.is_empty() => ids,
            Err(e) if !e.is::<certificate::NoIdentities>() => return Ok(Outcome::Failure(t::cert_open_failed().into())),
            _ => return Ok(Outcome::Failure(t::cert_no_eligible().into())),
        };
        let choices = ids
            .into_iter()
            .map(|id| Choice {
                label: format!("{} · {:.12}", id.display_name(), id.fingerprint),
                issuer: t::cert_issuer(id.issuer_name(), edit::document::day_text(&id.expires)),
                fingerprint: id.fingerprint.clone(),
                key: Arc::new(Mutex::new(id)),
            })
            .collect();
        Ok(Outcome::Loaded { choices, fields: certificate::unsigned_fields(&doc), can_certify: !doc.is_signed() })
    });
}

fn save(s: &mut App, tx: &mut Tx) {
    let Some(st) = &s.signatures.state else { return };
    if !st.current(s) || st.job.is_some() {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let session = Arc::downgrade(&st.session);
    let stem = tab.path.file_stem().unwrap_or_default().to_string_lossy();
    let options = FileDialogOptions { title: t::cert_title().into(), file_name: Some(t::cert_filename(stem)), ..Default::default() }
        .filter("PDF", &["pdf"]);
    tx.pick_save_file(options, move |s: &mut App, result, _| {
        if session.upgrade().is_none() || !active(s) {
            return;
        }
        let target = match result {
            Ok(Some(target)) => target,
            Ok(None) => return,
            Err(e) => {
                s.signatures.form.error = Some(t::cert_failure(e));
                return;
            }
        };
        let Some(doc) = s.tab().and_then(|t| t.edit.editor.as_ref()).map(|ed| ed.doc.clone()) else { return };
        let Some(st) = &mut s.signatures.state else { return };
        let form = &mut s.signatures.form;
        let Some(choice) = form.choices.get(form.identity) else { return };
        let key = choice.key.clone();
        let placement = match form.field.checked_sub(1) {
            Some(i) => Placement::Field(form.fields[i].clone()),
            None => Placement::Invisible,
        };
        let show_details = form.field > 0 && form.details;
        let certify = form.certify;
        let reason = form.reason.text.clone();
        let location = form.location.text.clone();
        form.error = None;
        form.menu = None;
        st.work(move || {
            let identity = key.lock().map_err(|_| Problem::Read)?;
            let options = Options {
                identity: &identity,
                pin: None,
                timestamp: None,
                placement,
                appearance: None,
                reason: &reason,
                location: &location,
                contact: "",
                show_details,
                certify,
                pkcs7: false,
                long_term: None,
            };
            Ok(match certificate::sign_bytes(doc, options) {
                Ok(bytes) => Outcome::Signed(target, bytes),
                Err(e) => Outcome::Failure(t::cert_failure(e)),
            })
        });
    });
}

fn hint(k: &Kit, words: impl Into<String>) -> El {
    text(words.into()).font(k.ty.small).color(k.c.text_muted).wrap().w_full()
}

fn choose(k: &Kit, file: Option<&Picked>, kind: Input, label: &'static str, key: &'static str) -> El {
    let button =
        Button::new(label).variant(ButtonVariant::Outline).on_press(move |s: &mut App, tx: &mut Tx| pick(s, tx, kind)).build(k).key(key);
    let mut row = row().w_full().gap(8.0).center_y().child(button);
    if let Some(file) = file {
        row = row.child(text(file.name.clone()).font(k.ty.ui).color(k.c.text_base).truncate_middle().min_w(0.0).shrink());
    }
    row
}

fn source(form: &Form, k: &Kit) -> El {
    let modes = SegmentedControl::new(&[t::cert_file(), t::web_sign_format()], Some(usize::from(form.pem)))
        .width(Some(448.0))
        .label(t::cert_source())
        .on_pick(|s: &mut App, i, _: &mut Tx| {
            let form = &mut s.signatures.form;
            if form.pem != (i == 1) {
                *form = Form::default();
                form.pem = i == 1;
            }
        });
    let mut body = col().w_full().gap(12.0).child(modes.build(k).key("web-sign-mode")).child(hint(k, t::web_sign_local()));
    if form.file.is_none() {
        return body;
    }
    let kind = if form.pem { Input::Certificates } else { Input::Archive };
    body = body.child(choose(k, form.file.as_ref(), kind, t::stamps_choose_file(), "web-sign-file"));
    if form.pem {
        let mut key = choose(k, form.key.as_ref(), Input::Key, t::web_sign_key(), "web-sign-key");
        if form.key.is_some() {
            key = key.child(
                Button::new(t::clear())
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| {
                        s.signatures.form.key = None;
                        s.signatures.form.error = None;
                    })
                    .build(k)
                    .key("web-sign-clear"),
            );
        }
        body = body.child(hint(k, t::web_sign_pem())).child(key);
    }
    let input = TextInput::new(&form.secret)
        .secure()
        .invalid(form.error.as_deref() == Some(t::cert_open_failed()))
        .label(t::password())
        .width(None)
        .on_edit(|s: &mut App| &mut s.signatures.form.secret)
        .on_change(|s: &mut App, _: &mut Tx| s.signatures.form.error = None)
        .on_submit(load);
    body.child(Field::new().label(t::password()).control(input.build(k).key("web-sign-password")).build(k))
}

fn select(k: &Kit, layer: &mut Vec<El>, form: &Form, menu: Menu) -> El {
    let (key, label, index, labels): (_, _, _, Vec<&str>) = match menu {
        Menu::Identity => ("web-sign-id", t::cert_pick(), form.identity, form.choices.iter().map(|c| c.label.as_str()).collect()),
        Menu::Purpose => (
            "web-sign-purpose",
            t::cert_sign_new_kind(),
            usize::from(form.certify.unwrap_or_default()),
            vec![t::cert_sign_new_approve(), t::cert_sign_new_lock(), t::cert_sign_new_forms(), t::cert_sign_new_notes()],
        ),
        Menu::Field => (
            "web-sign-field",
            t::cert_field(),
            form.field,
            std::iter::once(t::web_sign_invisible()).chain(form.fields.iter().map(String::as_str)).collect(),
        ),
    };
    let count = labels.len();
    let options = labels.into_iter().enumerate().map(|(i, label)| SelectOption::new(i.to_string(), label));
    let control = Select::options(key, options)
        .appearance(SelectAppearance::Field)
        .width(448.0)
        .label(label)
        .current(Some(&index.to_string()))
        .open(form.menu == Some(menu))
        .on_toggle(move |s: &mut App| {
            let form = &mut s.signatures.form;
            form.menu = (form.menu != Some(menu)).then_some(menu);
        })
        .on_close(move |s: &mut App| {
            if s.signatures.form.menu == Some(menu) {
                s.signatures.form.menu = None;
            }
        })
        .on_choose(move |s: &mut App, value: &str, _: &mut Tx| {
            let form = &mut s.signatures.form;
            form.menu = None;
            if let Ok(i) = value.parse::<usize>()
                && i < count
            {
                form.error = None;
                match menu {
                    Menu::Identity => form.identity = i,
                    Menu::Purpose => form.certify = (i != 0).then_some(i as u8),
                    Menu::Field => {
                        form.field = i;
                        form.details = i > 0;
                    }
                }
            }
        })
        .build(k, layer);
    Field::new().label(label).control(control).build(k).key(format!("{key}-row"))
}

fn details(form: &Form, k: &Kit, layer: &mut Vec<El>) -> El {
    let choice = &form.choices[form.identity];
    let mut body = col().w_full().gap(12.0).child(select(k, layer, form, Menu::Identity)).child(hint(k, choice.issuer.clone())).child(
        col().w_full().gap(4.0).child(hint(k, t::signature_fingerprint())).child(
            text(choice.fingerprint.clone())
                .font(k.ty.small)
                .color(k.c.text_base)
                .dir(rune::Direction::Ltr)
                .wrap_anywhere()
                .w_full()
                .selectable(true),
        ),
    );
    if form.can_certify {
        body = body.child(select(k, layer, form, Menu::Purpose));
    }
    if form.fields.is_empty() {
        body = body.child(hint(k, t::web_sign_invisible()));
    } else {
        body = body.child(select(k, layer, form, Menu::Field));
    }
    if form.field > 0 {
        body = body.child(
            Checkbox::new(form.details)
                .label(t::cert_details())
                .on_toggle(|s: &mut App| {
                    let form = &mut s.signatures.form;
                    form.details = !form.details;
                })
                .build(k)
                .key("web-sign-details"),
        );
    }
    for (key, label, value) in
        [("web-sign-reason", t::cert_reason(), &form.reason), ("web-sign-location", t::cert_location(), &form.location)]
    {
        let input = TextInput::new(value).label(label).width(None).on_edit(move |s: &mut App| {
            let form = &mut s.signatures.form;
            if key == "web-sign-reason" { &mut form.reason } else { &mut form.location }
        });
        body = body.child(Field::new().label(label).control(input.build(k).key(key)).build(k).key(format!("{key}-row")));
    }
    body
}

pub(crate) fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>, size: (f32, f32), insets: rune::ChromeInsets, reduced_motion: bool) {
    let Some(st) = s.signatures.state.as_ref().filter(|st| st.current(s)) else { return };
    if !st.signing {
        if st.preview.is_some() {
            return view::dialog(s, k, layer, size, insets, reduced_motion);
        }
        if let Some(panel) = view::panel(s, k) {
            Dialog::new("web-sign-verify", t::web_sign_verify())
                .header(false)
                .width(480.0)
                .height((size.1 - 32.0).clamp(0.0, 600.0))
                .open(true)
                .on_close(close)
                .child(panel.w_full())
                .build(k, layer);
        }
        return;
    }
    let Some(tab) = s.tab() else { return };
    let form = &s.signatures.form;
    let ready = !form.choices.is_empty();
    let busy = st.job.is_some();
    let mut body = if ready { details(form, k, layer) } else { source(form, k) };
    if let Some(words) = form.error.as_deref().or_else(|| st.problem.map(|_| t::cert_open_failed())) {
        body = body.child(chrome::inline_error("web-sign-error", words.to_owned(), k).w_full());
    }
    let mut actions = row().w_full().gap(8.0).center_y();
    if ready && !busy {
        actions = actions.child(
            Button::new(t::back())
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| {
                    s.signatures.form = Form::default();
                })
                .build(k)
                .key("web-sign-back"),
        );
    }
    let (label, action): (_, fn(&mut App, &mut Tx)) = if ready {
        (t::web_sign_save(), save)
    } else if form.file.is_some() {
        (t::scan_continue(), load)
    } else {
        (t::stamps_choose_file(), load)
    };
    actions = actions
        .child(el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("web-sign-cancel"))
        .child(chrome::busy_button(label, busy, ButtonVariant::Submit, k).on_press(action).build(k).key("web-sign-ok"));
    Dialog::new("web-sign", t::cert_title())
        .description(t::cert_about(&tab.title))
        .width(480.0)
        .fit()
        .open(true)
        .close_button(false)
        .on_close(close)
        .body_scrollable(true)
        .child(if busy { body.inert() } else { body }.px(16.0).pb(12.0))
        .footer(actions)
        .build(k, layer);
}
