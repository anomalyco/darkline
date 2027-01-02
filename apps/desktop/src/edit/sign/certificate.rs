//! Certificate signing is a save of a separate copy. The visual signature picker shares
//! the normal placement gesture, but never commits an unsigned stamp to the editor.
use super::{fit, library, open_create, paper_box};
use crate::app::App;
use reader_i18n::t;
use reader_ops::edit::certificate::{
    self, Candidate, CertPurpose, Identity, IneligibleReason, LongTerm, Options, Placement, Source,
    TimestampServer, UsagePolicy,
};
use rune::{El, FileDialogOptions, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Field, Kit, SegmentedControl, Select,
    SelectAppearance, SelectOption, TextInput,
};
use rune_theme_opencode::icons as ic;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver},
};
use zeroize::{Zeroize, Zeroizing};

mod cloud;
pub(crate) use cloud::error_text as provider_error;

#[derive(Default)]
pub(in crate::edit) struct State {
    tab: Option<u64>,
    revision: u64,
    target: Option<String>,
    source: Provider,
    store: Store,
    file: Option<PathBuf>,
    key_file: Option<PathBuf>,
    local_name: TextEdit,
    secret: TextEdit,
    #[cfg(not(feature = "mas"))]
    tokens: Vec<certificate::Token>,
    #[cfg(not(feature = "mas"))]
    token: usize,
    choices: Vec<Choice>,
    identity: usize,
    can_certify: bool,
    certify: Option<u8>,
    fields: Vec<String>,
    field: usize,
    pub(super) artwork: usize,
    show_details: bool,
    pub(super) preview_details: Option<certificate::SignerDetails>,
    reason: TextEdit,
    location: TextEdit,
    pub(super) placing: bool,
    pub(super) placed: Option<(usize, [f64; 4])>,
    url: TextEdit,
    timestamp: bool,
    custom: bool,
    root: Option<PathBuf>,
    crls: Vec<PathBuf>,
    archive: bool,
    menu: Option<&'static str>,
    error: Option<String>,
    missing_pin: bool,
    bad_password: bool,
    invalid_url: bool,
    details_error: Option<DetailsError>,
    job: Option<Receiver<Result<Outcome, String>>>,
    cloud: cloud::State,
    paused_for_settings: bool,
    policy_at_pause: bool,
    loaded_with_secret: bool,
    reloading: bool,
    unlock_again: bool,
    preferred_choice: Option<(String, Option<String>)>,
}

/// A signer-details problem shown under the fields it belongs to, not as a failed save.
struct DetailsError {
    message: String,
    reason: bool,
    location: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Provider {
    #[default]
    File,
    #[cfg(not(feature = "mas"))]
    Card,
    Local,
    Cloud,
    #[cfg(any(windows, target_os = "macos"))]
    System,
}

#[derive(Default, PartialEq)]
enum Store {
    #[default]
    Unchecked,
    #[cfg(any(windows, target_os = "macos"))]
    Empty,
    Opening,
}

struct Choice {
    name: String,
    signer: String,
    issuer: String,
    expires: String,
    not_before: String,
    token: Option<String>,
    needs_pin: bool,
    fingerprint: String,
    non_document_signing: bool,
    ineligible: Option<IneligibleReason>,
    purposes: Vec<CertPurpose>,
    key: Option<Arc<Mutex<Identity>>>,
}

impl Choice {
    fn is_eligible(&self) -> bool {
        self.key.is_some() && self.ineligible.is_none()
    }

    fn is_standard(&self) -> bool {
        self.is_eligible() && !self.non_document_signing
    }

    fn opt_in_eligible(&self) -> bool {
        self.ineligible
            .is_some_and(IneligibleReason::opt_in_eligible)
    }

    fn group_label(&self) -> &'static str {
        if self.is_standard() {
            t::cert_group_ready()
        } else if self.non_document_signing || self.opt_in_eligible() {
            t::cert_status_unmarked()
        } else {
            t::cert_status_cant_sign()
        }
    }

    fn status_badge(&self) -> Option<&'static str> {
        match self.ineligible {
            Some(IneligibleReason::Expired) => Some(t::cert_cloud_status_expired()),
            Some(IneligibleReason::NotYetValid) => Some(t::cert_status_future()),
            Some(IneligibleReason::KeyUsageExcludesSigning) => Some(t::cert_status_cant_sign()),
            Some(IneligibleReason::EkuExcludesDocumentSigning) => Some(t::cert_status_unmarked()),
            Some(IneligibleReason::EkuExcludedByPolicy) => Some(t::cert_status_blocked()),
            Some(IneligibleReason::IncompatiblePurpose) => Some(t::cert_status_other_use()),
            Some(IneligibleReason::UnsupportedKey) => Some(t::cert_status_key()),
            None if self.non_document_signing => Some(t::cert_status_unmarked()),
            None => None,
        }
    }

    fn sort_rank(&self) -> u8 {
        if self.is_eligible() {
            u8::from(self.non_document_signing)
        } else if self.opt_in_eligible() {
            2
        } else {
            3
        }
    }

    fn downgrade_non_document(&mut self) {
        if self.non_document_signing && self.ineligible.is_none() {
            self.key = None;
            self.needs_pin = false;
            self.non_document_signing = false;
            self.ineligible = Some(IneligibleReason::EkuExcludesDocumentSigning);
        }
    }
}

enum Outcome {
    #[cfg(not(feature = "mas"))]
    Tokens(Vec<certificate::Token>),
    Loaded {
        choices: Vec<Choice>,
        fields: Vec<String>,
        can_certify: bool,
    },
    NoIdentities,
    #[cfg(any(windows, target_os = "macos"))]
    StoreOpened(bool),
    Signed(PathBuf),
    Cloud(cloud::Outcome),
}

impl State {
    pub(super) fn active(&self) -> bool {
        self.tab.is_some()
    }

    pub(super) fn is_for(&self, tab: u64) -> bool {
        self.tab == Some(tab)
    }

    pub(super) fn visible(&self, s: &App) -> bool {
        !self.placing
            && !(self.paused_for_settings && s.settings.open)
            && s.tab().is_some_and(|t| self.tab == Some(t.id))
    }

    fn clear_secret(&mut self) {
        self.secret.text.zeroize();
        self.secret = TextEdit::default();
    }

    fn set_key_file(&mut self, path: Option<PathBuf>) {
        self.key_file = path;
        self.error = None;
        self.bad_password = false;
        self.clear_secret();
    }

    fn needs_position(&self) -> bool {
        self.field == 0 && (self.show_details || self.artwork > 0) && self.placed.is_none()
    }

    pub(super) fn saving(&self) -> bool {
        (self.job.is_some() && !self.choices.is_empty() && !self.reloading)
            || (self.source == Provider::Cloud && self.job.is_some() && self.cloud.signing())
    }

    fn work(&mut self, job: impl FnOnce() -> Result<Outcome, String> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        self.menu = None;
        self.error = None;
        self.bad_password = false;
        if let Err(e) = crate::background::spawn("sign", move || {
            let _ = tx.send(job());
            crate::boot::wake();
        }) {
            self.job = None;
            self.error = Some(t::cert_failure(e));
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.secret.text.zeroize();
    }
}

fn current_policy() -> UsagePolicy {
    if crate::signatures::allow_non_document_certs() {
        UsagePolicy::AllowNonDocumentSigning
    } else {
        UsagePolicy::Strict
    }
}

fn choice_key(choice: &Choice) -> (String, Option<String>) {
    (choice.fingerprint.clone(), choice.token.clone())
}

fn find_preferred(choices: &[Choice], preferred: Option<(String, Option<String>)>) -> usize {
    preferred
        .and_then(|(fingerprint, token)| {
            choices
                .iter()
                .position(|choice| choice.fingerprint == fingerprint && choice.token == token)
                .or_else(|| choices.iter().position(|choice| choice.fingerprint == fingerprint))
        })
        .unwrap_or(0)
}

fn display_date(raw: &str) -> String {
    // Non-breaking hyphens keep ISO dates intact when the issuer line wraps beside a badge.
    raw.get(..10).unwrap_or(raw).replace('-', "‑")
}

fn downgrade_non_document_choices(st: &mut State) {
    if st.preferred_choice.is_none() {
        st.preferred_choice = st.choices.get(st.identity).map(choice_key);
    }
    for choice in &mut st.choices {
        choice.downgrade_non_document();
    }
    st.choices.sort_by_key(Choice::sort_rank);
    st.identity = find_preferred(&st.choices, st.preferred_choice.take());
    st.clear_secret();
    st.missing_pin = false;
    st.menu = None;
}

fn ensure_eligible_selection(st: &mut State) -> bool {
    let selection = st
        .choices
        .get(st.identity)
        .map(|choice| (choice.is_eligible(), choice.non_document_signing));
    match selection {
        Some((true, true)) if !crate::signatures::allow_non_document_certs() => {
            downgrade_non_document_choices(st);
            false
        }
        Some((true, _)) => true,
        _ => false,
    }
}

pub(crate) fn open(s: &mut App) {
    begin(s, None);
}

pub(crate) fn open_field(s: &mut App, name: String) {
    begin(s, Some(name));
}

fn begin(s: &mut App, target: Option<String>) {
    if s.edit.sg.cert.active() || !super::super::commit_typing(s) {
        return;
    }
    super::super::find_fields::close(s);
    super::super::markup::set_tool(s, super::Tool::Select);
    if super::super::editor(s).is_none() {
        return;
    }
    library(s);
    // A card is the likely key for a person with the eID middleware, so it is offered first.
    #[cfg(not(feature = "mas"))]
    let card = certificate::eid_module();
    #[cfg(feature = "mas")]
    let card: Option<std::path::PathBuf> = None;
    if let Some((id, revision)) = s.tab().map(|t| (t.id, t.edit.rev())) {
        let mut state = State::default();
        state.tab = Some(id);
        state.revision = revision;
        state.show_details = target.is_some();
        state.target = target;
        #[cfg(not(feature = "mas"))]
        {
            state.source = if card.is_some() { Provider::Card } else { Provider::File };
        }
        state.file = card;
        state.cloud.init(s.dirs.as_ref());
        s.edit.sg.cert = state;
    }
}

pub(super) fn close(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    if st.saving() {
        return;
    }
    if st.source == Provider::Cloud {
        st.cloud.cancel_wait();
    }
    let placing = st.placing;
    st.clear_secret();
    *st = State::default();
    if placing {
        s.edit.sg.placing = None;
        s.edit.placement.invalidate();
    }
    super::close_create(s);
}

pub(super) fn placed(s: &mut App, page: usize, rect: [f64; 4]) {
    let st = &mut s.edit.sg.cert;
    st.placing = false;
    st.preview_details = None;
    st.placed = Some((page, rect));
    s.edit.placement.invalidate();
}

// Keep the retry with the document it belongs to, including when the user switches
// tabs just after a failure arrives. A PIN must be entered again.
fn keep_retry(s: &mut App) {
    let mut retry = std::mem::take(&mut s.edit.sg.cert);
    retry.clear_secret();
    if let Some(origin) = s.tabs.iter_mut().find(|t| Some(t.id) == retry.tab) {
        origin.edit.signing_retry = Some(Box::new(retry));
    }
}

pub(super) fn poll(s: &mut App) -> super::Poll {
    if !s.edit.sg.cert.active()
        && let Some(retry) = s.tab_mut().and_then(|t| t.edit.signing_retry.take())
    {
        s.edit.sg.cert = *retry;
        if !s.edit.sg.cert.choices.is_empty()
            && !crate::signatures::allow_non_document_certs()
            && s.edit
                .sg
                .cert
                .choices
                .iter()
                .any(|choice| choice.non_document_signing)
        {
            downgrade_non_document_choices(&mut s.edit.sg.cert);
        }
        return super::Poll::Changed;
    }
    let tab = s.tab().map(|t| t.id);
    {
        let st = &mut s.edit.sg.cert;
        if st.active() && st.tab != tab && !st.saving() {
            // Leaving ends a placement, including one re-placing a failed save: that
            // retry, error and choices included, still goes with its document.
            if st.placing {
                st.placing = false;
                st.preview_details = None;
                s.edit.sg.placing = None;
                s.edit.placement.invalidate();
            }
            let retry = st.error.is_some()
                && (!st.choices.is_empty()
                    || (st.source == Provider::Cloud && !st.cloud.choices.is_empty()));
            if retry {
                keep_retry(s);
            } else {
                close(s);
            }
            return super::Poll::Changed;
        }
    }
    let mut reload = false;
    {
        let st = &mut s.edit.sg.cert;
        if st.paused_for_settings && !s.settings.open {
            st.paused_for_settings = false;
            let now = crate::signatures::allow_non_document_certs();
            let before = st.policy_at_pause;
            if now != before {
                st.preferred_choice = st.choices.get(st.identity).map(choice_key);
                if !now {
                    downgrade_non_document_choices(st);
                } else if st.source != Provider::Local && st.source != Provider::Cloud {
                    if st.loaded_with_secret {
                        st.choices.clear();
                        st.identity = 0;
                        st.error = None;
                        st.missing_pin = false;
                        st.bad_password = false;
                        st.unlock_again = true;
                    } else {
                        reload = true;
                    }
                }
            }
            if !reload {
                return super::Poll::Changed;
            }
        }
    }
    if reload {
        reload_without_secret(s);
        return super::Poll::Changed;
    }
    if !s.edit.sg.cert.choices.is_empty()
        && !crate::signatures::allow_non_document_certs()
        && s.edit
            .sg
            .cert
            .choices
            .iter()
            .any(|choice| choice.non_document_signing)
    {
        downgrade_non_document_choices(&mut s.edit.sg.cert);
        return super::Poll::Changed;
    }
    if s.edit.sg.cert.source == Provider::Cloud && cloud::poll_link(s) {
        return super::Poll::Changed;
    }
    let st = &mut s.edit.sg.cert;
    let Some(job) = &st.job else {
        return super::Poll::Idle;
    };
    let result = match job.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return super::Poll::Idle,
        Err(e) => Err(e.to_string()),
    };
    st.job = None;
    st.store = Store::Unchecked;
    let was_reloading = st.reloading;
    st.reloading = false;
    match result {
        Ok(Outcome::Cloud(result)) => {
            cloud::on_outcome(s, result, tab);
            return super::Poll::Changed;
        }
        #[cfg(not(feature = "mas"))]
        Ok(Outcome::Tokens(tokens)) => {
            st.tokens = tokens;
            st.token = 0;
        }
        Ok(Outcome::Loaded {
            choices,
            fields,
            can_certify,
        }) => {
            st.unlock_again = false;
            st.error = None;
            let identity = find_preferred(&choices, st.preferred_choice.take());
            if let Some(name) = &st.target {
                let Some(i) = fields.iter().position(|f| f == name) else {
                    st.error = Some(t::cert_changed().to_string());
                    return super::Poll::Changed;
                };
                st.field = i + 1;
            }
            st.choices = choices;
            st.identity = identity;
            st.fields = fields;
            st.can_certify = can_certify;
            st.clear_secret();
        }
        #[cfg(any(windows, target_os = "macos"))]
        Ok(Outcome::NoIdentities) if st.source == Provider::System => {
            if was_reloading {
                st.choices.clear();
                st.identity = 0;
            }
            st.store = Store::Empty;
        }
        Ok(Outcome::NoIdentities) => {
            if was_reloading {
                st.choices.clear();
                st.identity = 0;
            }
            st.error = Some(t::cert_none_found().to_string());
        }
        #[cfg(any(windows, target_os = "macos"))]
        Ok(Outcome::StoreOpened(opened)) => {
            st.store = Store::Empty;
            if !opened {
                st.error = Some(t::cert_store_failed().to_owned());
            }
        }
        Ok(Outcome::Signed(path)) => {
            let foreground = st.tab == tab;
            close(s);
            if foreground {
                s.open_path(path);
            } else {
                s.open_in_background(path);
            }
        }
        Err(e) if !st.choices.is_empty() && !was_reloading => {
            st.cloud.abort_worker();
            st.error = Some(t::cert_failure(e));
            if st.tab != tab {
                keep_retry(s);
            }
            return super::Poll::SaveFailed;
        }
        Err(e) => {
            if was_reloading {
                st.choices.clear();
                st.identity = 0;
            }
            st.cloud.abort_worker();
            st.bad_password = st.source == Provider::File && st.choices.is_empty();
            st.error = Some(if st.bad_password {
                t::cert_open_failed().to_owned()
            } else {
                t::cert_failure(e)
            });
        }
    }
    super::Poll::Changed
}

pub(crate) fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let tab = s.tabs.iter().find(|t| t.edit.signing_retry.is_some())?;
    let id = tab.id;
    let title = tab.edit.signing_retry.as_ref()?.error.clone()?;
    let fix = Button::new(t::img_export_try_again())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |s: &mut App| {
            if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                s.activate(i);
            }
        })
        .build(crate::chrome::capsule_kit(k.dark))
        .key("cert-retry");
    Some(crate::chrome::error_pill(
        crate::chrome::Failed {
            key: "cert-error-pill",
            title,
            about: Some(tab.title.clone()),
            fix: Some(fix),
            details: None,
            close: |s| {
                if let Some(t) = s.tabs.iter_mut().find(|t| t.edit.signing_retry.is_some()) {
                    t.edit.signing_retry = None;
                }
            },
        },
        k,
    ))
}

fn selected_file(k: &Kit, path: &Path, pick: fn(&mut App, &mut Tx)) -> El {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let choose = t::stamps_choose_file();
    let font = k.ty.ui;
    let align = if crate::i18n::direction() == rune::Direction::Rtl {
        rune::Align::End
    } else {
        rune::Align::Start
    };
    Button::new(format!("{choose} {name}"))
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Large)
        .icon(&ic::FILE_DOCUMENT)
        .label_with(move |_, ink| {
            text(name)
                .font(font)
                .color(ink)
                .dir(rune::Direction::Ltr)
                .align(align)
                .truncate_middle()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
        })
        .trailing(text(choose).font(k.ty.small_medium).color(k.c.text_muted))
        .help(path.display().to_string())
        .on_press(pick)
        .build(k)
}

pub(crate) fn optional_file(
    k: &Kit,
    key: &'static str,
    label: &'static str,
    path: Option<&Path>,
    pick: fn(&mut App, &mut Tx),
    clear: fn(&mut App),
) -> El {
    let controls = row().w_full().gap(8.0).center_y();
    match path {
        Some(path) => controls
            .child(
                selected_file(k, path, pick)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .key(key),
            )
            .child(
                Button::new(t::clear())
                    .variant(ButtonVariant::Ghost)
                    .on_press(clear)
                    .build(k)
                    .key(format!("{key}-clear")),
            ),
        None => controls.child(
            Button::new(label)
                .variant(ButtonVariant::Outline)
                .icon(&ic::FOLDER)
                .on_press(pick)
                .build(k)
                .key(key),
        ),
    }
}

fn pick_root(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::cert_root().into(),
        ..Default::default()
    }
    .filter("PEM", &["pem", "crt"]);
    crate::files::ask_open(tx, options, |s, paths, _| {
        if let Some(path) = paths.into_iter().next() {
            s.edit.sg.cert.root = Some(path);
            s.edit.sg.cert.error = None;
        }
    });
}

fn pick_crls(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::cert_sign_new_crls().into(),
        ..Default::default()
    }
    .filter("CRL", &["crl", "der"]);
    crate::files::ask_open(tx, options, |s, paths, _| {
        let st = &mut s.edit.sg.cert;
        if st.timestamp && st.job.is_none() {
            for path in paths {
                if !st.crls.contains(&path) {
                    st.crls.push(path);
                }
            }
        }
    });
}

fn read_crls(paths: &[PathBuf]) -> Result<Vec<Vec<u8>>, String> {
    // Match the signing provider's limits before retaining the files in memory.
    if paths.len() > 64 {
        return Err(t::cert_sign_new_crl_limit().to_owned());
    }
    let mut remaining = 32 << 20;
    let mut lists = Vec::with_capacity(paths.len());
    for path in paths {
        let _scope = crate::files::acquire_scope(path);
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        file.take(remaining + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| t::cert_sign_new_crl_limit().to_owned())?;
        lists.push(bytes);
    }
    Ok(lists)
}

fn pkcs12(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("p12") || ext.eq_ignore_ascii_case("pfx"))
}

fn pick_key(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::cert_sign_new_key().into(),
        add_to_recent: false,
        ..Default::default()
    }
    .filter("PEM / DER", &["pem", "key", "der", "pk8"]);
    crate::files::ask_open(tx, options, |s, paths, tx| {
        let st = &mut s.edit.sg.cert;
        if st.source == Provider::File
            && st.file.is_some()
            && let Some(path) = paths.into_iter().next()
        {
            st.set_key_file(Some(path));
            tx.focus_when_shown("cert-secret", false);
        }
    });
}

fn pick_file(s: &mut App, tx: &mut Tx) {
    let kind = s.edit.sg.cert.source;
    let options = FileDialogOptions {
        title: t::cert_title().into(),
        add_to_recent: false,
        ..Default::default()
    };
    #[cfg(not(feature = "mas"))]
    let options = if kind == Provider::File {
        options.filter(
            "PKCS#12 / PEM / DER",
            &["p12", "pfx", "pem", "crt", "cer", "der"],
        )
    } else {
        options.filter("PKCS#11", &["dll", "so", "dylib"])
    };
    #[cfg(feature = "mas")]
    let options = options.filter("PKCS#12 / PEM / DER", &["p12", "pfx", "pem", "crt", "cer", "der"]);
    crate::files::ask_open(tx, options, move |s, paths, tx| {
        let st = &mut s.edit.sg.cert;
        if st.active()
            && st.source == kind
            && let Some(path) = paths.into_iter().next()
        {
            st.file = Some(path);
            st.set_key_file(None);
            if kind == Provider::File {
                tx.focus_when_shown("cert-secret", false);
            }
        }
    });
}

#[cfg(not(feature = "mas"))]
fn find_tokens(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    let Some(module) = st.file.clone() else {
        return;
    };
    if st.source == Provider::Card && st.job.is_none() {
        st.work(move || match certificate::tokens(&module) {
            Ok(tokens) if tokens.is_empty() => Ok(Outcome::NoIdentities),
            Ok(tokens) => Ok(Outcome::Tokens(tokens)),
            Err(e) => Err(e.to_string()),
        });
    }
}

fn signing_document(s: &mut App) -> Option<reader_ops::edit::EditDoc> {
    let tab = s.tab()?;
    match tab.edit.editor.as_ref()?.signature_edit(&tab.path) {
        Ok((doc, _)) => Some(doc),
        Err(e) => {
            s.edit.sg.cert.error = Some(t::cert_failure(e));
            None
        }
    }
}

fn load(s: &mut App, tx: &mut Tx) {
    let Some(doc) = signing_document(s) else {
        return;
    };
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() {
        return;
    }
    st.reloading = false;
    st.loaded_with_secret = !st.secret.text.is_empty();
    #[cfg(not(feature = "mas"))]
    {
        st.loaded_with_secret |= st.source == Provider::Card
            && st.tokens.get(st.token).is_some_and(|token| token.needs_pin);
    }
    let policy = current_policy();
    let source = match (st.source, st.file.clone()) {
        (Provider::File, Some(path)) if pkcs12(&path) => Some(Source::Pkcs12(path)),
        (Provider::File, Some(certificates)) => Some(Source::Pem {
            certificates,
            key: st.key_file.clone(),
        }),
        (Provider::Local, _) => {
            let name = st.local_name.text.trim();
            if name.is_empty() || name.chars().count() > 45 {
                st.error = Some(
                    if name.is_empty() {
                        t::sign_need_name()
                    } else {
                        t::cert_sign_new_name_limit()
                    }
                    .to_owned(),
                );
                tx.focus_when_shown("cert-local-name", false);
                return;
            }
            None
        }
        #[cfg(not(feature = "mas"))]
        (Provider::Card, Some(module)) if !st.tokens.is_empty() => {
            let token = &st.tokens[st.token];
            if token.needs_pin && st.secret.text.is_empty() {
                st.missing_pin = true;
                tx.focus_when_shown("cert-secret", false);
                return;
            }
            Some(Source::Pkcs11Login {
                module,
                token: token.name.clone(),
            })
        }
        #[cfg(not(feature = "mas"))]
        (Provider::Card, Some(path)) => Some(Source::Pkcs11(path)),
        #[cfg(any(windows, target_os = "macos"))]
        (Provider::System, _) => Some(Source::System),
        _ => return pick_file(s, tx),
    };
    let local_name = st.local_name.text.trim().to_owned();
    let pw = Zeroizing::new(st.secret.text.clone());
    st.clear_secret();
    st.work(move || outcome_for(doc, source, local_name, pw, policy));
}

fn choice_from_candidate(candidate: Candidate) -> Choice {
    match candidate {
        Candidate::Eligible(id) => {
            let signer = id.display_name();
            let label = id
                .token
                .as_ref()
                .map_or_else(|| signer.clone(), |token| format!("{signer} · {token}"));
            let fingerprint = id.fingerprint.clone();
            let issuer = id.issuer_name();
            let expires = display_date(&id.expires);
            let not_before = display_date(&id.not_before());
            let token = id.token.clone();
            Choice {
                name: format!(
                    "{label} · {}",
                    fingerprint.get(..12).unwrap_or(&fingerprint)
                ),
                signer,
                issuer,
                expires,
                not_before,
                token,
                needs_pin: id.needs_pin,
                fingerprint,
                non_document_signing: id.is_non_document_signing(),
                ineligible: None,
                purposes: id.purposes().to_vec(),
                key: Some(Arc::new(Mutex::new(id))),
            }
        }
        Candidate::Ineligible(cert) => {
            let signer = cert.display_name;
            let label = cert
                .token
                .as_ref()
                .map_or_else(|| signer.clone(), |token| format!("{signer} · {token}"));
            let fingerprint = cert.fingerprint;
            let expires = display_date(&cert.expires);
            let not_before = display_date(&cert.not_before);
            Choice {
                name: format!(
                    "{label} · {}",
                    fingerprint.get(..12).unwrap_or(&fingerprint)
                ),
                signer,
                issuer: cert.issuer_name,
                expires,
                not_before,
                token: cert.token,
                needs_pin: false,
                fingerprint,
                non_document_signing: false,
                ineligible: Some(cert.reason),
                purposes: cert.purposes,
                key: None,
            }
        }
    }
}

fn outcome_for(
    doc: reader_ops::edit::EditDoc,
    source: Option<Source>,
    local_name: String,
    pw: Zeroizing<String>,
    policy: UsagePolicy,
) -> Result<Outcome, String> {
    let loaded = match source {
        Some(source) => {
            let _scopes = match &source {
                Source::Pkcs12(p) => (Some(crate::files::acquire_scope(p)), None),
                Source::Pem { certificates, key } => (
                    Some(crate::files::acquire_scope(certificates)),
                    key.as_deref().map(crate::files::acquire_scope),
                ),
                _ => (None, None),
            };
            source.candidates(&pw, policy)
        }
        None => certificate::create_local(&local_name)
            .and_then(|pem| Identity::from_pem(&pem, None, ""))
            .map(|ids| ids.into_iter().map(Candidate::Eligible).collect()),
    };
    let candidates = match loaded {
        Ok(candidates) if candidates.is_empty() => return Ok(Outcome::NoIdentities),
        Ok(candidates) => candidates,
        Err(e) if e.is::<certificate::NoIdentities>() => return Ok(Outcome::NoIdentities),
        Err(e) => return Err(e.to_string()),
    };
    let choices = candidates.into_iter().map(choice_from_candidate).collect();
    Ok(Outcome::Loaded {
        choices,
        fields: certificate::unsigned_fields(&doc),
        can_certify: !doc.is_signed(),
    })
}

fn reload_without_secret(s: &mut App) {
    s.edit.sg.cert.reloading = true;
    let Some(doc) = signing_document(s) else {
        s.edit.sg.cert.reloading = false;
        return;
    };
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() {
        st.reloading = false;
        return;
    }
    let source = match (st.source, st.file.clone()) {
        (Provider::File, Some(path)) if pkcs12(&path) => Some(Source::Pkcs12(path)),
        (Provider::File, Some(certificates)) => Some(Source::Pem {
            certificates,
            key: st.key_file.clone(),
        }),
        #[cfg(not(feature = "mas"))]
        (Provider::Card, Some(module)) if !st.tokens.is_empty() => {
            let token = &st.tokens[st.token];
            if token.needs_pin {
                st.reloading = false;
                return;
            }
            Some(Source::Pkcs11Login {
                module,
                token: token.name.clone(),
            })
        }
        #[cfg(not(feature = "mas"))]
        (Provider::Card, Some(path)) => Some(Source::Pkcs11(path)),
        #[cfg(any(windows, target_os = "macos"))]
        (Provider::System, _) => Some(Source::System),
        _ => {
            st.reloading = false;
            return;
        }
    };
    let policy = current_policy();
    let pw = Zeroizing::new(String::new());
    st.work(move || outcome_for(doc, source, String::new(), pw, policy));
    if st.job.is_none() {
        st.reloading = false;
    }
}

fn back(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    st.clear_secret();
    #[cfg(not(feature = "mas"))]
    st.tokens.clear();
    st.choices.clear();
    st.missing_pin = false;
    st.invalid_url = false;
    st.details_error = None;
    st.identity = 0;
    st.crls.clear();
    st.archive = false;
    st.field = 0;
    st.menu = None;
    st.error = None;
    st.unlock_again = false;
    st.preferred_choice = None;
}

fn begin_placement(s: &mut App, tx: &mut Tx, signer: &str) -> bool {
    let st = &s.edit.sg.cert;
    let details = if st.show_details {
        Some(certificate::SignerDetails::for_preview(
            signer.to_owned(),
            &st.reason.text,
            &st.location.text,
        ))
    } else {
        None
    };
    if let Some(details) = &details
        && let Err(e) = details.validate()
    {
        let fallback = e.to_string();
        let (message, reason, location, focus) = match e {
            certificate::SignerDetailsError::MissingGlyph(c) => {
                let reason = st.reason.text.contains(c);
                let location = st.location.text.contains(c);
                let focus = if reason {
                    "cert-reason"
                } else if location {
                    "cert-location"
                } else {
                    "cert-id-trigger"
                };
                (
                    t::text_box_cant_set(format!("“{c}”")),
                    reason,
                    location,
                    focus,
                )
            }
            certificate::SignerDetailsError::FontUnavailable => (
                t::edit_fonts_missing().to_owned(),
                false,
                false,
                "cert-details",
            ),
            certificate::SignerDetailsError::EmptyName => (fallback, false, false, "cert-details"),
        };
        s.edit.sg.cert.details_error = Some(DetailsError {
            message,
            reason,
            location,
        });
        tx.focus_when_shown(focus, false);
        return false;
    }
    s.edit.sg.cert.details_error = None;
    crate::reading::leave(s);
    crate::arrange::leave_grid(s);
    super::super::find_fields::close(s);
    super::super::crop::close(s);
    super::super::measure::close(s);
    super::super::stamping::reset(s);
    crate::snapshot::close(s);
    super::super::tool_palette::cancel_placing(s);
    s.edit.placement.invalidate();
    s.edit.sg.menu_open = false;
    s.edit.sg.plugin_placement = None;
    s.edit.sg.placing = s.edit.sg.cert.artwork.checked_sub(1);
    s.edit.sg.cert.preview_details = details;
    s.edit.sg.cert.placing = true;
    true
}

fn open_settings(s: &mut App, tx: &mut Tx) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() {
        return;
    }
    st.menu = None;
    st.paused_for_settings = true;
    st.policy_at_pause = crate::signatures::allow_non_document_certs();
    crate::settings::open_at(s, "signatures", tx);
    tx.focus_when_shown("settings-non-doc-certs-toggle", false);
}

fn save(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    let id = tab.id;
    let revision = tab.edit.rev();
    let stem = tab.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    {
        let st = &s.edit.sg.cert;
        if st.tab != Some(id) || st.job.is_some() || st.reloading {
            return;
        }
        if st.revision != revision {
            s.edit.sg.cert.error = Some(t::cert_changed().to_string());
            return;
        }
    }
    if !ensure_eligible_selection(&mut s.edit.sg.cert) {
        return;
    }
    let st = &s.edit.sg.cert;
    if st.needs_position() {
        let signer = if st.show_details {
            let Some(choice) = st.choices.get(st.identity) else {
                return;
            };
            choice.signer.clone()
        } else {
            String::new()
        };
        begin_placement(s, tx, &signer);
        return;
    }
    if st.timestamp && st.custom && !TimestampServer::valid_url(st.url.text.trim()) {
        s.edit.sg.cert.invalid_url = true;
        tx.focus_when_shown("cert-url", false);
        return;
    }
    if st
        .choices
        .get(st.identity)
        .is_some_and(|choice| choice.needs_pin)
        && st.secret.text.is_empty()
    {
        s.edit.sg.cert.missing_pin = true;
        tx.focus_when_shown("cert-secret", false);
        return;
    }
    let options = FileDialogOptions {
        title: t::cert_title().into(),
        file_name: Some(t::cert_filename(stem)),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s, path, _| {
        let Some(tab) = s.tab().filter(|t| t.id == id) else {
            return;
        };
        if tab.edit.rev() != revision {
            s.edit.sg.cert.error = Some(t::cert_changed().to_string());
            return;
        }
        {
            let st = &s.edit.sg.cert;
            if st.tab != Some(id) || st.job.is_some() || st.reloading {
                return;
            }
        }
        if !ensure_eligible_selection(&mut s.edit.sg.cert) {
            return;
        }
        let Some(doc) = signing_document(s) else {
            return;
        };
        let sg = &mut s.edit.sg;
        let st = &mut sg.cert;
        if st.tab != Some(id) || st.job.is_some() || st.reloading {
            return;
        }
        let Some(choice) = st.choices.get(st.identity) else {
            return;
        };
        let Some(key) = choice.key.clone() else {
            return;
        };
        let sig = st
            .artwork
            .checked_sub(1)
            .and_then(|i| sg.library.as_ref()?.get(i))
            .map(|a| a.sig.clone());
        let placement = if st.field > 0 {
            Placement::Field(st.fields[st.field - 1].clone())
        } else if let Some((page, rect)) = st.placed {
            Placement::New { page, rect }
        } else {
            Placement::Invisible
        };
        let pin = Zeroizing::new(st.secret.text.clone());
        st.clear_secret();
        let url = st.timestamp.then(|| {
            if st.custom {
                st.url.text.trim()
            } else {
                TimestampServer::DIGICERT_URL
            }
            .to_owned()
        });
        let root = if st.custom { st.root.clone() } else { None };
        let certify = st.certify;
        let crls = st.crls.clone();
        let archive = st.archive;
        let (reason, location, show_details) = (
            st.reason.text.clone(),
            st.location.text.clone(),
            st.show_details,
        );
        st.work(move || {
            let _root_scope = root.as_deref().map(crate::files::acquire_scope);
            let _crl_scopes: Vec<_> = crls.iter().map(|p| crate::files::acquire_scope(p)).collect();
            let timestamp = url
                .map(|url| TimestampServer::new(&url, root.as_deref()))
                .transpose()
                .map_err(|e| e.to_string())?;
            let long_term = if timestamp.is_some() && !crls.is_empty() {
                Some(LongTerm {
                    crls: read_crls(&crls)?,
                    ocsps: vec![],
                    archive,
                    fetch: false,
                })
            } else {
                None
            };
            let identity = key.lock().map_err(|e| e.to_string())?;
            let pin = (!pin.is_empty()).then_some(pin.as_str());
            let options = Options {
                certify,
                pkcs7: false,
                long_term: long_term.as_ref(),
                identity: &identity,
                pin,
                timestamp: timestamp.as_ref(),
                placement,
                appearance: sig.as_ref(),
                reason: &reason,
                location: &location,
                contact: "",
                show_details,
            };
            let _out_scope = crate::files::acquire_scope(&path);
            certificate::sign_copy(doc, &path, options).map_err(|e| e.to_string())?;
            crate::files::remember_scope(&path);
            Ok(Outcome::Signed(path))
        });
    });
}

fn secret(st: &State, k: &Kit, label: &'static str, submit: fn(&mut App, &mut Tx)) -> El {
    let input = TextInput::new(&st.secret)
        .secure()
        .invalid(st.missing_pin || st.bad_password)
        .label(label)
        .width(None)
        .on_edit(|s: &mut App| &mut s.edit.sg.cert.secret)
        .on_change(|s: &mut App, _: &mut Tx| {
            s.edit.sg.cert.error = None;
            s.edit.sg.cert.missing_pin = false;
            s.edit.sg.cert.bad_password = false;
        })
        .on_submit(submit);
    Field::new()
        .label(label)
        .control(input.build(k).key("cert-secret"))
        .build(k)
        .key("cert-credentials")
}

pub(crate) fn ca_disclosure(k: &Kit, key: &'static str, open: fn(&mut App)) -> El {
    k.interactive(
        row()
            .key(key)
            .self_start()
            .center_y()
            .gap(6.0)
            .h(22.0)
            .role("button")
            .label(t::cert_cloud_ca_custom())
            .focusable(true)
            .press_on_return()
            .cursor(rune::Cursor::Pointer)
            .focus_ring(2.0, 2.0, k.c.border_focus)
            .on_press(open)
            .child(
                rune::icon(&ic::CHEVRON_RIGHT, 12.0)
                    .mirror_in_rtl()
                    .color(k.c.icon_muted),
            )
            .child(
                text(t::cert_cloud_ca_custom())
                    .font(k.ty.small_medium)
                    .color(k.c.text_muted),
            ),
    )
}

fn card(k: &Kit) -> El {
    col()
        .w_full()
        .gap(12.0)
        .padding(14.0)
        .radius(10.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_muted)
}

fn hint(words: impl Into<String>, k: &Kit) -> El {
    text(words.into())
        .font(k.ty.small)
        .color(k.c.text_muted)
        .wrap()
        .w_full()
}

#[cfg(not(feature = "mas"))]
fn unlock(st: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let picker = Picker {
        key: "cert-token",
        label: t::cert_card(),
        values: st.tokens.iter().map(|t| t.name.clone()).collect(),
        index: st.token,
    };
    let mut body = card(k)
        .key("cert-token-body")
        .w_full()
        .gap(12.0)
        .child(picker.build(st, k, layer, |s, i| {
            let st = &mut s.edit.sg.cert;
            st.token = i;
            st.missing_pin = false;
            st.clear_secret();
        }))
        .child(hint(t::cert_token_hint(), k));
    if st.tokens[st.token].needs_pin {
        if st.unlock_again {
            body = body.child(hint(t::cert_unlock_again().to_owned(), k).key("cert-unlock-again"));
        }
        body = body.child(secret(st, k, t::cert_pin(), load));
        if st.missing_pin {
            body = body.child(
                crate::chrome::inline_error("cert-pin-error", t::cert_pin_needed().to_owned(), k)
                    .w_full(),
            );
        }
    }
    body
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn open_store() -> bool {
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    let id = objc2_foundation::NSString::from_str("com.apple.keychainaccess");
    ws.URLForApplicationWithBundleIdentifier(&id).is_some_and(|url| ws.openURL(&url))
}

#[cfg(all(target_os = "macos", not(feature = "mas")))]
fn open_store() -> bool {
    std::process::Command::new("/usr/bin/open")
        .args(["-b", "com.apple.keychainaccess"])
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(windows)]
fn open_store() -> bool {
    // certmgr opens the current user's store, the same scope as the signing provider.
    let system = std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("System32");
    let console = system.join("certmgr.msc");
    system.is_absolute()
        && console.is_file()
        && std::process::Command::new(system.join("mmc.exe"))
            .arg(console)
            .spawn()
            .is_ok()
}

#[cfg(any(windows, target_os = "macos"))]
fn empty_store(st: &State, k: &Kit) -> El {
    #[cfg(target_os = "macos")]
    let (about, open) = (t::cert_keychain_hint(), t::cert_open_keychain());
    #[cfg(windows)]
    let (about, open) = (t::cert_windows_hint(), t::cert_open_windows());
    let icon = if st.store == Store::Opening {
        rune_kit::Spinner::new()
            .size(12.0)
            .color(crate::chrome::progress(k, k.c.text_muted))
            .build(k)
    } else {
        rune::icon(&ic::ARROW_UP_RIGHT, 12.0).color(k.c.icon_faint)
    };
    let action = Button::new(open)
        .variant(ButtonVariant::Outline)
        .trailing(icon)
        .on_press(|s: &mut App| {
            let st = &mut s.edit.sg.cert;
            st.work(|| Ok(Outcome::StoreOpened(open_store())));
            if st.job.is_some() {
                st.store = Store::Opening;
            }
        })
        .build(k)
        .key("cert-open-store");
    col()
        .key("cert-empty-store")
        .w_full()
        .gap(4.0)
        .child(
            text(t::cert_store_empty())
                .font(k.ty.ui_medium)
                .color(k.c.text_strong)
                .wrap()
                .w_full(),
        )
        .child(hint(about, k))
        .child(row().mt(4.0).child(action))
}

fn providers() -> Vec<(Provider, &'static str)> {
    vec![
        (Provider::File, t::menu_file()),
        #[cfg(not(feature = "mas"))]
        (Provider::Card, t::cert_card()),
        (Provider::Local, t::cert_sign_new_local()),
        (Provider::Cloud, t::cert_cloud()),
        #[cfg(windows)]
        (Provider::System, "Windows"),
        #[cfg(target_os = "macos")]
        (Provider::System, "Keychain"),
    ]
}

fn pick_source(s: &mut App, i: usize, tx: &mut Tx) {
    let Some((provider, _)) = providers().get(i).copied() else {
        return;
    };
    let st = &mut s.edit.sg.cert;
    if st.source == provider {
        return;
    }
    st.source = provider;
    st.store = Store::Unchecked;
    st.file = None;
    st.set_key_file(None);
    st.menu = None;
    st.unlock_again = false;
    st.preferred_choice = None;
    if st.source == Provider::Local {
        if st.local_name.text.is_empty() {
            st.local_name = TextEdit::new(t::cert_sign_new_signer());
            st.local_name.anchor = 0;
        }
        tx.focus_when_shown("cert-local-name", false);
    }
    #[cfg(not(feature = "mas"))]
    if st.source == Provider::Card {
        st.file = certificate::eid_module();
    }
}

fn source(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.sg.cert;
    let providers = providers();
    let selected = providers.iter().position(|(p, _)| *p == st.source);
    let local = providers.iter().position(|(p, _)| *p == Provider::Local).unwrap_or(0);
    let cloud = providers.iter().position(|(p, _)| *p == Provider::Cloud).unwrap_or(0);
    let labels: Vec<String> = providers
        .iter()
        .map(|(_, label)| (*label).to_owned())
        .collect();
    let seg = SegmentedControl::new(&labels, selected)
        .width(Some(456.0))
        .label(t::cert_source())
        .segment_key(local, "cert-local")
        .segment_key(cloud, "cert-cloud")
        .on_pick(pick_source);
    let pick = if seg.labels_fit(k) {
        seg.build(k).key("cert-source")
    } else {
        let current = selected.unwrap_or(0).to_string();
        let options = labels
            .iter()
            .enumerate()
            .map(|(i, label)| SelectOption::new(i.to_string(), label.clone()));
        let select = Select::options("cert-source", options)
            .appearance(SelectAppearance::Field)
            .fill()
            .match_trigger_width()
            .label(t::cert_source())
            .current(Some(&current))
            .open(st.menu == Some("cert-source"))
            .on_toggle(|s: &mut App| {
                let st = &mut s.edit.sg.cert;
                st.menu = (st.menu != Some("cert-source")).then_some("cert-source");
            })
            .on_close(|s: &mut App| {
                if s.edit.sg.cert.menu == Some("cert-source") {
                    s.edit.sg.cert.menu = None;
                }
            })
            .on_choose(|s: &mut App, v: &str, tx: &mut Tx| {
                s.edit.sg.cert.menu = None;
                if let Ok(i) = v.parse::<usize>() {
                    pick_source(s, i, tx);
                }
            });
        Field::new()
            .label(t::cert_source())
            .control(select.build(k, layer))
            .build(k)
            .key("cert-source-row")
    };
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut body = col().key("cert-source-body").w_full().gap(12.0).child(pick);
    #[cfg(any(windows, target_os = "macos"))]
    if st.store != Store::Unchecked {
        body = body.child(empty_store(st, k));
    }
    if st.source == Provider::Cloud {
        return cloud::source_body(s, k, layer, body);
    }
    let outer = body;
    let mut body = card(k);
    if st.source == Provider::Local {
        let input = TextInput::new(&st.local_name)
            .label(t::sign_name())
            .placeholder(t::sign_your_name())
            .invalid(st.error.is_some())
            .width(None)
            .on_edit(|s: &mut App| &mut s.edit.sg.cert.local_name)
            .on_change(|s: &mut App, _: &mut Tx| {
                let st = &mut s.edit.sg.cert;
                st.error = (st.local_name.text.trim().chars().count() > 45)
                    .then(|| t::cert_sign_new_name_limit().to_owned());
            })
            .on_submit(load);
        return outer.child(
            body.child(hint(t::cert_sign_new_local_hint(), k)).child(
                Field::new()
                    .label(t::sign_name())
                    .control(input.build(k).key("cert-local-name"))
                    .build(k)
                    .key("cert-name-row"),
            ),
        );
    }
    #[cfg(not(feature = "mas"))]
    if st.source == Provider::Card {
        body = body.child(hint(t::cert_module(), k).key("cert-module"));
    } else if st.source == Provider::File && st.file.is_none() {
        body = body.child(hint(t::cert_sign_new_formats(), k));
    }
    #[cfg(feature = "mas")]
    if st.source == Provider::File && st.file.is_none() {
        body = body.child(hint(t::cert_sign_new_formats(), k));
    }
    if let Some(path) = &st.file {
        body = body.child(selected_file(k, path, pick_file).w_full().key("cert-file"));
        if st.source == Provider::File {
            if !pkcs12(path) {
                let key = optional_file(
                    k,
                    "cert-key",
                    t::cert_sign_new_key(),
                    st.key_file.as_deref(),
                    pick_key,
                    |s| {
                        s.edit.sg.cert.set_key_file(None);
                    },
                );
                body = body.child(key.key("cert-key-row"));
            }
            if st.unlock_again {
                body =
                    body.child(hint(t::cert_unlock_again().to_owned(), k).key("cert-unlock-again"));
            }
            body = body.child(secret(st, k, t::password(), load));
        }
        #[cfg(not(feature = "mas"))]
        if st.source == Provider::Card {
            body = body.child(
                Button::new(t::cert_private())
                    .variant(ButtonVariant::Outline)
                    .on_press(find_tokens)
                    .build(k)
                    .key("cert-private"),
            );
        }
    }
    outer.child(body)
}

struct Picker {
    key: &'static str,
    label: &'static str,
    values: Vec<String>,
    index: usize,
}

impl Picker {
    fn build(self, st: &State, k: &Kit, layer: &mut Vec<El>, choose: fn(&mut App, usize)) -> El {
        let Self {
            key,
            label,
            values,
            index,
        } = self;
        // A PDF can name a field exactly like one of our menu actions.
        let count = values.len();
        let options = values
            .into_iter()
            .enumerate()
            .map(|(i, label)| SelectOption::new(i.to_string(), label));
        let select = Select::options(key, options)
            .appearance(SelectAppearance::Field)
            .fill()
            .match_trigger_width()
            .label(label)
            .current(Some(&index.to_string()))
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
                if let Ok(i) = v.parse::<usize>()
                    && i < count
                {
                    choose(s, i);
                }
            });
        Field::new()
            .label(label)
            .control(select.build(k, layer))
            .build(k)
            .key(format!("{key}-row"))
    }
}

fn status_notice(choice: &Choice) -> String {
    match choice.ineligible {
        None => t::cert_unmarked_on().to_owned(),
        Some(IneligibleReason::EkuExcludesDocumentSigning) => t::cert_unmarked_off().to_owned(),
        Some(IneligibleReason::Expired) => t::cert_cloud_err_expired().to_owned(),
        Some(IneligibleReason::NotYetValid) => t::cert_future(&choice.not_before),
        Some(IneligibleReason::KeyUsageExcludesSigning) => t::cert_cant_sign().to_owned(),
        Some(IneligibleReason::EkuExcludedByPolicy) => t::cert_blocked().to_owned(),
        Some(IneligibleReason::IncompatiblePurpose) => t::cert_other_use().to_owned(),
        Some(IneligibleReason::UnsupportedKey) => t::cert_key_unsupported().to_owned(),
    }
}

fn purpose_labels(purposes: &[CertPurpose]) -> Vec<&'static str> {
    let mut labels = Vec::new();
    for purpose in purposes {
        let label = match purpose {
            CertPurpose::ClientAuth => t::cert_use_sign_in(),
            CertPurpose::SmartCardLogon => t::cert_use_smart_card(),
            CertPurpose::EmailProtection => t::cert_use_email(),
            CertPurpose::ServerAuth | CertPurpose::WebsiteAuth => t::cert_use_website(),
            CertPurpose::CodeSigning => t::cert_use_software(),
            CertPurpose::TimeStamping => t::cert_use_timestamp(),
            CertPurpose::OcspSigning => t::cert_use_status(),
        };
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

fn id_picker(st: &State, k: &Kit, layer: &mut Vec<El>, label: &'static str) -> El {
    let grouped = st.choices.len() >= 2 && st.choices.iter().any(|choice| !choice.is_standard());
    let options: Vec<SelectOption> = st
        .choices
        .iter()
        .enumerate()
        .map(|(i, choice)| {
            let mut option = SelectOption::new(i.to_string(), choice.name.clone());
            if grouped {
                option = option.group(choice.group_label());
            }
            if let Some(badge) = choice.status_badge() {
                option = option.detail(badge);
            }
            option
        })
        .collect();
    let count = st.choices.len();
    let select = Select::options("cert-id", options)
        .appearance(SelectAppearance::Field)
        .fill()
        .match_trigger_width()
        .label(label)
        .current(Some(&st.identity.to_string()))
        .open(st.menu == Some("cert-id"))
        .on_toggle(|s: &mut App| {
            let st = &mut s.edit.sg.cert;
            st.menu = (st.menu != Some("cert-id")).then_some("cert-id");
        })
        .on_close(|s: &mut App| {
            if s.edit.sg.cert.menu == Some("cert-id") {
                s.edit.sg.cert.menu = None;
            }
        })
        .on_choose(move |s: &mut App, v: &str, _: &mut Tx| {
            let st = &mut s.edit.sg.cert;
            st.menu = None;
            st.error = None;
            if let Ok(i) = v.parse::<usize>()
                && i < count
            {
                st.identity = i;
                st.missing_pin = false;
                st.details_error = None;
                st.clear_secret();
            }
        });
    Field::new()
        .label(label)
        .control(select.build(k, layer))
        .build(k)
        .key("cert-id-row")
}

fn details(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.sg.cert;
    let label = if st.source == Provider::Local {
        t::cert_sign_new_local_cert()
    } else {
        t::cert_pick()
    };
    let Some(id) = st.choices.get(st.identity) else {
        return col().key("cert-details-body").w_full().gap(12.0);
    };
    let identity = id_picker(st, k, layer, label);
    let mut meta = row().w_full().center_y().gap(8.0).child(
        hint(t::cert_issuer(&id.issuer, &id.expires), k)
            .help(id.fingerprint.clone())
            .grow(1.0)
            .min_w(0.0),
    );
    if let Some(badge) = id.status_badge() {
        meta = meta.child(
            text(badge)
                .key("cert-status-badge")
                .font(k.ty.small_medium)
                .color(k.c.text_muted)
                .px(6.0)
                .py(3.0)
                .radius(5.0)
                .fill(k.c.layer_02),
        );
    }
    let mut holder = card(k)
        .key("cert-holder")
        .w_full()
        .gap(8.0)
        .child(identity)
        .child(meta);
    if id.ineligible.is_some() || id.non_document_signing {
        let notice = status_notice(id);
        holder = holder.child(
            row()
                .key("cert-status-notice")
                .w_full()
                .gap(6.0)
                .items_start()
                .child(rune::icon(&ic::INFO, 14.0).color(k.c.icon_muted))
                .child(
                    text(notice)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0)
                        .mt(1.0),
                ),
        );
        let purposes = purpose_labels(&id.purposes);
        if !purposes.is_empty() {
            holder = holder
                .child(hint(t::cert_issued_for(purposes.join(" · ")), k).key("cert-issued-for"));
        }
    }
    if id.opt_in_eligible() && !st.reloading {
        holder = holder.child(
            row().child(
                Button::new(t::agents_open_settings())
                    .variant(ButtonVariant::Outline)
                    .on_press(open_settings)
                    .build(k)
                    .key("cert-open-settings"),
            ),
        );
    }
    let mut body = col()
        .key("cert-details-body")
        .w_full()
        .gap(12.0)
        .child(holder);
    if !id.is_eligible() {
        return body;
    }
    if id.needs_pin {
        body = body.child(secret(st, k, t::cert_pin(), save));
        if st.missing_pin {
            body = body.child(
                crate::chrome::inline_error("cert-pin-error", t::cert_pin_needed().to_owned(), k)
                    .w_full(),
            );
        }
    }
    signing_fields(s, k, layer, body)
}

fn signing_fields(s: &App, k: &Kit, layer: &mut Vec<El>, mut body: El) -> El {
    let st = &s.edit.sg.cert;
    let mut appearance = row().w_full().gap(12.0);
    if st.can_certify {
        let picker = Picker {
            key: "cert-purpose",
            label: t::cert_sign_new_kind(),
            values: [
                t::cert_sign_new_approve(),
                t::cert_sign_new_lock(),
                t::cert_sign_new_forms(),
                t::cert_sign_new_notes(),
            ]
            .map(str::to_owned)
            .into(),
            index: usize::from(st.certify.unwrap_or_default()),
        };
        appearance = appearance.child(
            picker
                .build(st, k, layer, |s, i| {
                    s.edit.sg.cert.certify = (i != 0).then_some(i as u8)
                })
                .grow(1.0)
                .min_w(0.0),
        );
    }
    if st.target.is_none() && !st.fields.is_empty() {
        let values = std::iter::once(t::cert_new().to_owned())
            .chain(st.fields.iter().cloned())
            .collect();
        let picker = Picker {
            key: "cert-field",
            label: t::cert_field(),
            values,
            index: st.field,
        };
        body = body.child(picker.build(st, k, layer, |s, i| {
            s.edit.sg.cert.field = i;
            s.edit.sg.cert.placed = None;
            s.edit.sg.cert.details_error = None;
        }));
    }
    let saved = s.edit.sg.library.as_deref().unwrap_or_default();
    let mut values = vec![t::cert_no_art().to_owned()];
    values.extend((1..=saved.len()).map(t::sign_signature_n));
    values.push(t::sign_create().to_owned());
    let picker = Picker {
        key: "cert-art",
        label: t::cert_artwork(),
        values,
        index: st.artwork,
    };
    appearance = appearance.child(
        picker
            .build(st, k, layer, |s, i| {
                if i > library(s).len() {
                    open_create(s);
                } else {
                    s.edit.sg.cert.artwork = i;
                    s.edit.sg.cert.placed = None;
                }
            })
            .grow(1.0)
            .min_w(0.0),
    );
    body = body.child(appearance);
    let mut preview = row()
        .key("cert-appearance-preview")
        .w_full()
        .center_y()
        .gap(8.0);
    let thumbnail = st
        .artwork
        .checked_sub(1)
        .and_then(|i| saved.get(i))
        .and_then(|s| s.thumb.as_ref());
    if let Some(thumb) = thumbnail {
        let [w, h] = fit(thumb, [200.0, 36.0]);
        preview = preview.child(
            paper_box("cert-preview", k)
                .size(216.0, 48.0)
                .center()
                .child(el().size(w, h).pixels(&thumb.0).label(t::stamp_preview())),
        );
    }
    if let Some((page, _)) = st.placed {
        preview = preview
            .child(
                text(t::page_n(page + 1))
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            )
            .child(
                Button::new(t::sign_place())
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.edit.sg.cert.placed = None)
                    .build(k)
                    .key("cert-move"),
            );
    }
    if thumbnail.is_some() || st.placed.is_some() {
        body = body.child(preview);
    }
    body = body.child(
        Checkbox::new(st.show_details)
            .label(t::cert_details())
            .on_toggle(|s: &mut App| {
                let st = &mut s.edit.sg.cert;
                st.show_details = !st.show_details;
                st.placed = None;
                st.details_error = None;
            })
            .build(k)
            .key("cert-details"),
    );
    body = body
        .child(el().h(1.0).w_full().fill(k.c.border_muted))
        .child(
            text(t::cert_options())
                .font(k.ty.small_medium)
                .color(k.c.text_muted),
        );
    let mut metadata = row().key("cert-metadata").w_full().gap(12.0);
    for (tag, label, value) in [
        ("cert-reason", t::cert_reason(), &st.reason),
        ("cert-location", t::cert_location(), &st.location),
    ] {
        let invalid = st.details_error.as_ref().is_some_and(|e| {
            if tag == "cert-reason" {
                e.reason
            } else {
                e.location
            }
        });
        let input = TextInput::new(value)
            .invalid(invalid)
            .label(label)
            .width(None)
            .on_edit(move |s: &mut App| {
                let st = &mut s.edit.sg.cert;
                if tag == "cert-reason" {
                    &mut st.reason
                } else {
                    &mut st.location
                }
            })
            .on_change(|s: &mut App, _: &mut Tx| s.edit.sg.cert.details_error = None);
        metadata = metadata.child(
            Field::new()
                .label(label)
                .control(input.build(k).key(tag))
                .build(k)
                .key(format!("{tag}-row"))
                .grow(1.0)
                .min_w(0.0),
        );
    }
    body = body.child(metadata);
    if let Some(err) = &st.details_error {
        body = body.child(
            crate::chrome::inline_error("cert-details-error", err.message.clone(), k).w_full(),
        );
    }
    body = body.child(
        Checkbox::new(st.timestamp)
            .label(t::cert_add_time())
            .on_toggle(|s: &mut App| {
                let st = &mut s.edit.sg.cert;
                st.timestamp = !st.timestamp;
                st.invalid_url = false;
                st.error = None;
            })
            .build(k)
            .key("cert-add-time"),
    );
    if !st.timestamp {
        return body;
    }
    let picker = Picker {
        key: "cert-server",
        label: t::cert_server(),
        values: vec!["DigiCert".into(), t::cert_custom().into()],
        index: usize::from(st.custom),
    };
    body = body.child(
        col()
            .w_full()
            .gap(4.0)
            .key("cert-service")
            .child(picker.build(st, k, layer, |s, i| {
                let st = &mut s.edit.sg.cert;
                st.custom = i == 1;
                st.invalid_url = false;
            }))
            .child(hint(t::cert_time_privacy(), k)),
    );
    if st.custom {
        body = body.child(custom_server(st, k));
    }
    if st.source != Provider::Local {
        body = body.child(validation(st, k));
    }
    body
}

fn custom_server(st: &State, k: &Kit) -> El {
    let mut body = col().key("cert-custom-server").w_full().gap(12.0);
    let input = TextInput::new(&st.url)
        .invalid(st.invalid_url)
        .label(t::cert_url())
        .width(None)
        .on_edit(|s: &mut App| &mut s.edit.sg.cert.url)
        .on_change(|s: &mut App, _: &mut Tx| {
            s.edit.sg.cert.error = None;
            s.edit.sg.cert.invalid_url = false;
            s.edit.sg.cert.root = None;
        });
    body = body.child(
        Field::new()
            .label(t::cert_url())
            .control(input.build(k).key("cert-url"))
            .build(k)
            .key("cert-timestamp"),
    );
    if st.invalid_url {
        body = body.child(
            crate::chrome::inline_error("cert-url-error", t::cert_bad_url().to_owned(), k).w_full(),
        );
    } else if !st.url.text.trim().is_empty() {
        let root = optional_file(
            k,
            "cert-root",
            t::cert_root(),
            st.root.as_deref(),
            pick_root,
            |s| s.edit.sg.cert.root = None,
        );
        body = body.child(root.key("cert-authority"));
    }
    body
}

fn validation(st: &State, k: &Kit) -> El {
    let mut controls = row()
        .key("cert-crl-files")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            Button::new(t::cert_sign_new_crls())
                .variant(ButtonVariant::Outline)
                .icon(&ic::FOLDER)
                .on_press(pick_crls)
                .build(k)
                .key("cert-crls"),
        );
    if !st.crls.is_empty() {
        let names = st
            .crls
            .iter()
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy())
            .collect::<Vec<_>>()
            .join(" · ");
        controls = controls
            .child(
                text(names.clone())
                    .help(names)
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .truncate_middle()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                Button::new(t::clear())
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| {
                        s.edit.sg.cert.crls.clear();
                        s.edit.sg.cert.archive = false;
                    })
                    .build(k)
                    .key("cert-crls-clear"),
            );
    }
    let mut body = col()
        .key("cert-validation")
        .w_full()
        .gap(4.0)
        .child(controls)
        .child(hint(t::cert_sign_new_lt(), k));
    if !st.crls.is_empty() {
        body = body.child(
            Checkbox::new(st.archive)
                .label(t::cert_sign_new_archive())
                .on_toggle(|s: &mut App| s.edit.sg.cert.archive = !s.edit.sg.cert.archive)
                .build(k)
                .mt(8.0)
                .key("cert-archive"),
        );
    }
    body
}

pub(super) fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.sg.cert;
    let Some(tab) = s.tab().filter(|t| st.tab == Some(t.id)) else {
        return;
    };
    if st.placing || s.edit.sg.create.is_some() || (st.paused_for_settings && s.settings.open) {
        return;
    }
    let mut kit = k.clone();
    let mut metrics = k
        .metrics
        .dialog
        .unwrap_or_else(|| rune_kit::DialogMetrics::kit(k));
    metrics.padding = 20.0;
    kit.metrics.dialog = Some(metrics);
    let k = &kit;
    if st.source == Provider::Cloud {
        cloud::dialog(s, k, layer);
        return;
    }
    let ready = !st.choices.is_empty();
    let busy = st.job.is_some();
    #[cfg(not(feature = "mas"))]
    let unlocking = !st.tokens.is_empty();
    #[cfg(feature = "mas")]
    let unlocking = false;
    let can_sign = !st.reloading && st.choices.get(st.identity).is_some_and(Choice::is_eligible);
    let mut body = if ready {
        details(s, k, layer)
    } else {
        source(s, k, layer)
    };
    #[cfg(not(feature = "mas"))]
    if !ready && unlocking {
        body = unlock(st, k, layer);
    }
    if !ready && let Some(e) = &st.error {
        body = body.child(crate::chrome::inline_error("cert-error", e.clone(), k).w_full());
    }
    let mut actions = row().w_full().gap(8.0).center_y();
    if (ready || unlocking) && !busy {
        actions = actions.child(
            Button::new(t::back())
                .variant(ButtonVariant::Ghost)
                .on_press(back)
                .build(k)
                .key("cert-back"),
        );
    }
    actions = actions.child(el().grow(1.0));
    if !busy || !ready || st.reloading {
        actions = actions.child(
            Button::new(t::cancel())
                .variant(ButtonVariant::Ghost)
                .on_press(close)
                .build(k)
                .key("cert-cancel"),
        );
    }
    let (label, act): (_, fn(&mut App, &mut Tx)) = if ready {
        (
            if st.needs_position() {
                t::sign_place()
            } else {
                t::cert_save()
            },
            save,
        )
    } else if unlocking {
        (t::password_unlock(), load)
    } else if st.store != Store::Unchecked {
        (t::cert_check_again(), load)
    } else if st.source == Provider::Local {
        (t::cert_sign_new_generate(), load)
    } else {
        #[cfg(not(feature = "mas"))]
        let pick = matches!(st.source, Provider::File | Provider::Card) && st.file.is_none();
        #[cfg(feature = "mas")]
        let pick = st.source == Provider::File && st.file.is_none();
        (
            if pick {
                t::stamps_choose_file()
            } else {
                t::scan_continue()
            },
            load,
        )
    };
    let working = busy && st.store != Store::Opening;
    if !ready || can_sign {
        actions = actions.child(
            crate::chrome::busy_button(label, working, ButtonVariant::Submit, k)
                .on_press(act)
                .build(k)
                .key("cert-ok"),
        );
    }
    // Signing options can scroll. Keep a failed save in view beside the retry action.
    if ready && let Some(e) = &st.error {
        actions = col()
            .w_full()
            .gap(8.0)
            .child(crate::chrome::inline_error("cert-error", e.clone(), k).w_full())
            .child(actions);
    }
    frame(
        st,
        &tab.title,
        k,
        layer,
        body,
        actions,
        busy && ready && !st.reloading,
    );
}

fn frame(
    st: &State,
    title: &str,
    k: &Kit,
    layer: &mut Vec<El>,
    body: El,
    actions: El,
    signing: bool,
) {
    let busy = st.job.is_some();
    let desc = match &st.target {
        Some(name) => t::cert_about_field(name, title),
        None => t::cert_about(title),
    };
    let scroll = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(if busy { body.inert() } else { body }.px(20.0).pb(18.0));
    crate::chrome::dialog("certificate", t::cert_title(), Some(desc), k)
        .width(496.0)
        .fit()
        .open(true)
        .close_disabled(signing)
        .on_close(close)
        .child(scroll)
        .child(crate::chrome::dialog_footer(actions, k))
        .build(k, layer);
}

#[cfg(all(test, feature = "mas"))]
mod tests {
    use super::*;

    #[test]
    fn providers_exclude_pkcs11_in_mas_builds() {
        let providers = providers();
        assert!(providers.iter().any(|(p, _)| *p == Provider::File));
        assert!(providers.iter().any(|(p, _)| *p == Provider::Local));
        assert!(providers.iter().any(|(p, _)| *p == Provider::Cloud));
        #[cfg(any(windows, target_os = "macos"))]
        assert!(providers.iter().any(|(p, _)| *p == Provider::System));
        let expected = if cfg!(any(windows, target_os = "macos")) {
            4
        } else {
            3
        };
        assert_eq!(providers.len(), expected);
    }
}
