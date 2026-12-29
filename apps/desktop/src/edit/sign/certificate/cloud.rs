//! Cloud signing (CSC API v2): connect, sign in, pick a certificate and approve the signature.
//! Tokens and secrets stay in this dialog's memory by default and are zeroized on disconnect or
//! close. When the user opts in to "Keep me signed in", only the session token (the refresh token
//! when issued, otherwise the service access token) is stored in the OS keychain, never in a plain
//! file and never PIN, OTP, SAD or client secret.
use super::{
    Picker, Provider, State as CertState, begin_placement, hint, optional_file, read_crls,
    signing_document, signing_fields,
};
use crate::app::App;
use crate::signatures::keychain::{self, StoredAuthMethod, StoredSession};
use crate::signatures::{SavedProvider, remember_provider, saved_providers};
use reader_i18n::t;
use reader_ops::edit::certificate::{
    self, LongTerm, Options, Placement, TimestampServer,
    csc::{
        self, AuthMode, CredentialInfo, CredentialScopeParams, CscAuthSlot, CscClient, CscConfig,
        CscError, CscErrorKind, CscSignAuth, LoopbackListener, OAuth2Endpoints, Pkce, ServiceInfo,
        build_authorize_url,
    },
};
use rune::{Direction, El, FileDialogOptions, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Field, Kit, TextInput};
use rune_theme_opencode::icons as ic;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Connect,
    SignIn,
    Details,
    Approve,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BusyOp {
    Connect,
    SignIn,
    Refresh,
    SendOtp,
    Sign,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AuthMethod {
    Browser,
    Client,
    Token,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionNotice {
    Expired,
    KeychainUnavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Browser,
    Device,
    Signing,
}

pub(super) struct Choice {
    cred: CredentialInfo,
    name: String,
    signer: String,
    details: String,
    fingerprint: String,
    status: Option<CscErrorKind>,
}

struct FooterError {
    message: String,
    error: Option<CscError>,
    details_open: bool,
}

impl FooterError {
    fn csc(error: CscError) -> Self {
        Self {
            message: error_text(error.kind).to_owned(),
            error: Some(error),
            details_open: false,
        }
    }
    fn plain(message: String) -> Self {
        Self {
            message,
            error: None,
            details_open: false,
        }
    }
}

pub(super) struct RestoredSession {
    pub(super) access_token: Zeroizing<String>,
    pub(super) refresh_token: Option<Zeroizing<String>>,
    pub(super) client_id: Option<String>,
    pub(super) choices: Vec<Choice>,
    pub(super) method: AuthMethod,
    pub(super) keychain_save_failed: bool,
}

pub(super) struct Connected {
    pub(super) config: CscConfig,
    pub(super) info: ServiceInfo,
    pub(super) endpoints: Option<OAuth2Endpoints>,
    pub(super) endpoints_error: Option<CscError>,
    pub(super) host: String,
    pub(super) restored: Option<RestoredSession>,
    pub(super) session_expired: bool,
    pub(super) restore_error: Option<CscError>,
}

pub(super) enum Outcome {
    Connected(Box<Connected>),
    SignedIn {
        access_token: Zeroizing<String>,
        refresh_token: Option<Zeroizing<String>>,
        choices: Vec<Choice>,
        method: AuthMethod,
        keychain_save_failed: bool,
    },
    Refreshed {
        choices: Vec<Choice>,
    },
    OtpSent,
    Failed {
        error: CscError,
    },
    SignFailed(CscError),
    SignFailedPlain(String),
}

#[derive(Default)]
pub(super) struct State {
    step: Step,
    saved: Vec<SavedProvider>,
    provider: usize,
    url: TextEdit,
    ca_path: Option<PathBuf>,
    ca_open: bool,
    config: Option<CscConfig>,
    info: Option<ServiceInfo>,
    endpoints: Option<OAuth2Endpoints>,
    endpoints_error: Option<CscError>,
    host: String,
    client_id: TextEdit,
    client_secret: TextEdit,
    sign_secret: Option<Zeroizing<String>>,
    token_input: TextEdit,
    method: usize,
    access_token: Option<Zeroizing<String>>,
    refresh_token: Option<Zeroizing<String>>,
    pub(super) choices: Vec<Choice>,
    selected: usize,
    url_error: Option<String>,
    client_id_error: Option<String>,
    client_secret_error: Option<String>,
    token_error: Option<String>,
    cred_error: Option<String>,
    footer_error: Option<FooterError>,
    pending_save_path: Option<PathBuf>,
    pin: TextEdit,
    otp: TextEdit,
    pin_error: Option<String>,
    otp_error: Option<String>,
    otp_sent: bool,
    cancel: Option<Arc<AtomicBool>>,
    link_rx: Option<Receiver<String>>,
    pending_url: Option<String>,
    copied: bool,
    busy: Option<BusyOp>,
    resume_credential: Option<String>,
    keep_signed_in: bool,
    session_notice: Option<SessionNotice>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.client_secret.text.zeroize();
        self.sign_secret.take();
        self.token_input.text.zeroize();
        self.pin.text.zeroize();
        self.otp.text.zeroize();
        self.access_token.take();
        self.refresh_token.take();
        self.cancel_wait();
    }
}

impl State {
    pub(super) fn init(&mut self, dirs: Option<&rune::dirs::AppDirs>) {
        self.saved = saved_providers(dirs);
        if let Some(provider) = self.saved.first() {
            self.provider = 0;
            self.url = TextEdit::new(provider.url.clone());
            self.client_id = TextEdit::new(provider.client_id.clone().unwrap_or_default());
            self.ca_path = provider.ca_path.clone().map(PathBuf::from);
        } else {
            self.provider = 0;
        }
    }

    pub(super) fn signing(&self) -> bool {
        self.busy == Some(BusyOp::Sign)
    }

    pub(super) fn cancel_wait(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    /// Clear waiting state after a worker exits without an outcome (for example, a panic).
    pub(super) fn abort_worker(&mut self) {
        self.cancel_wait();
        self.cancel = None;
        self.link_rx = None;
        self.pending_url = None;
        self.copied = false;
        self.busy = None;
    }

    fn clear_pin(&mut self) {
        self.pin.text.zeroize();
        self.pin = TextEdit::default();
        self.pin_error = None;
    }

    fn clear_otp(&mut self) {
        self.otp.text.zeroize();
        self.otp = TextEdit::default();
        self.otp_error = None;
    }

    fn clear_approval(&mut self) {
        self.clear_pin();
        self.clear_otp();
        self.otp_sent = false;
    }

    fn leave_session(&mut self) {
        self.cancel_wait();
        self.cancel = None;
        self.link_rx = None;
        self.pending_url = None;
        self.copied = false;
        self.busy = None;
        self.info = None;
        self.config = None;
        self.endpoints = None;
        self.endpoints_error = None;
        self.host.clear();
        self.access_token = None;
        self.refresh_token = None;
        self.choices.clear();
        self.selected = 0;
        self.resume_credential = None;
        self.pending_save_path = None;
        self.step = Step::Connect;
        self.method = 0;
        self.client_secret.text.zeroize();
        self.client_secret = TextEdit::default();
        self.sign_secret = None;
        self.token_input.text.zeroize();
        self.token_input = TextEdit::default();
        self.clear_approval();
        self.url_error = None;
        self.client_id_error = None;
        self.client_secret_error = None;
        self.token_error = None;
        self.cred_error = None;
        self.footer_error = None;
        self.keep_signed_in = false;
        self.session_notice = None;
    }
}

pub(crate) fn error_text(kind: CscErrorKind) -> &'static str {
    match kind {
        CscErrorKind::InvalidUrl | CscErrorKind::InsecureTransport => t::cert_cloud_https_only(),
        CscErrorKind::RedirectRefused => t::cert_cloud_err_redirect(),
        CscErrorKind::Timeout => t::cert_cloud_err_timeout(),
        CscErrorKind::ResponseTooLarge
        | CscErrorKind::MalformedResponse
        | CscErrorKind::ServerError
        | CscErrorKind::Protocol => t::cert_cloud_err_response(),
        CscErrorKind::Network => t::cert_cloud_err_reach(),
        CscErrorKind::UnsupportedVersion => t::cert_cloud_err_version(),
        CscErrorKind::Unauthorized => t::cert_cloud_err_session(),
        CscErrorKind::InvalidClient | CscErrorKind::InvalidGrant => t::cert_cloud_err_client(),
        CscErrorKind::AccessDenied => t::cert_cloud_err_denied(),
        CscErrorKind::InvalidPin => t::cert_cloud_err_pin(),
        CscErrorKind::PinLocked => t::cert_cloud_err_pin_locked(),
        CscErrorKind::InvalidOtp => t::cert_cloud_err_otp(),
        CscErrorKind::OtpExpired => t::cert_cloud_err_otp_expired(),
        CscErrorKind::InvalidSad => t::cert_cloud_err_sad(),
        CscErrorKind::CredentialExpired => t::cert_cloud_err_expired(),
        CscErrorKind::CredentialRevoked => t::cert_cloud_err_revoked(),
        CscErrorKind::CredentialDisabled => t::cert_cloud_err_disabled(),
        CscErrorKind::RateLimited => t::cert_cloud_err_rate(),
        CscErrorKind::StateMismatch => t::cert_cloud_err_state(),
        CscErrorKind::Cancelled => t::cert_cloud_err_timeout(),
        CscErrorKind::SignatureInvalid => t::cert_cloud_err_sig(),
        CscErrorKind::UnsupportedAlgorithm => t::cert_cloud_err_algo(),
    }
}

fn status_text(kind: CscErrorKind) -> &'static str {
    match kind {
        CscErrorKind::CredentialExpired => t::cert_cloud_status_expired(),
        CscErrorKind::CredentialRevoked => t::cert_cloud_status_revoked(),
        _ => t::cert_cloud_status_disabled(),
    }
}

fn details_text(error: &CscError) -> String {
    let mut parts = Vec::new();
    if let Some(code) = &error.code {
        parts.push(code.clone());
    }
    if let Some(status) = error.http_status {
        parts.push(status.to_string());
    }
    parts.join(" · ")
}

fn method_listed(methods: &[String], method: &str) -> bool {
    let short = method.rsplit('/').next().unwrap_or(method);
    methods.iter().any(|value| {
        let value = value.trim();
        let value = value
            .strip_prefix("/csc/v2/")
            .or_else(|| value.strip_prefix("csc/v2/"))
            .unwrap_or(value);
        let value = value.trim_start_matches('/');
        value.eq_ignore_ascii_case(method) || value.eq_ignore_ascii_case(short)
    })
}

fn can_send_otp(info: &ServiceInfo) -> bool {
    method_listed(&info.methods, "credentials/getChallenge")
        || method_listed(&info.methods, "credentials/sendOTP")
}

fn auth_methods(info: &ServiceInfo) -> Vec<AuthMethod> {
    let types: Vec<String> = info
        .auth_type
        .iter()
        .map(|value| value.trim().to_ascii_lowercase())
        .collect();
    let mut methods = Vec::new();
    if types.iter().any(|value| value == "oauth2code") {
        methods.push(AuthMethod::Browser);
    }
    if types.iter().any(|value| value == "oauth2client") {
        methods.push(AuthMethod::Client);
    }
    let external = types.iter().any(|value| value == "external");
    if external || methods.is_empty() {
        methods.push(AuthMethod::Token);
    }
    methods
}

fn method_label(method: AuthMethod) -> &'static str {
    match method {
        AuthMethod::Browser => t::cert_cloud_auth_browser(),
        AuthMethod::Client => t::cert_cloud_auth_client(),
        AuthMethod::Token => t::cert_cloud_auth_token(),
    }
}

fn current_method(cloud: &State) -> AuthMethod {
    let Some(info) = &cloud.info else {
        return AuthMethod::Token;
    };
    let methods = auth_methods(info);
    if methods.is_empty() {
        return AuthMethod::Token;
    }
    methods
        .get(cloud.method.min(methods.len() - 1))
        .copied()
        .unwrap_or(AuthMethod::Token)
}

fn provider_name(cloud: &State) -> String {
    let Some(info) = &cloud.info else {
        return t::cert_cloud().to_owned();
    };
    let cleaned = crate::signatures::provider_name(&info.name);
    if !cleaned.is_empty() {
        cleaned
    } else if !cloud.host.is_empty() {
        cloud.host.clone()
    } else {
        t::cert_cloud().to_owned()
    }
}

fn provider_labels(cloud: &State) -> Vec<String> {
    let mut labels: Vec<String> = cloud
        .saved
        .iter()
        .map(|provider| {
            let name = crate::signatures::provider_name(&provider.name);
            if name.is_empty() {
                provider.url.clone()
            } else {
                name.to_owned()
            }
        })
        .collect();
    labels.push(t::cert_cloud_custom().to_owned());
    labels.extend(csc::PRESETS.iter().map(crate::signatures::preset_name));
    labels
}

fn choose_provider(s: &mut App, i: usize) {
    let st = &mut s.edit.sg.cert;
    let cloud = &mut st.cloud;
    let saved_len = cloud.saved.len();
    cloud.provider = i;
    cloud.ca_open = false;
    cloud.url_error = None;
    cloud.footer_error = None;
    st.error = None;
    if i < saved_len {
        let provider = cloud.saved[i].clone();
        cloud.url = TextEdit::new(provider.url);
        cloud.client_id = TextEdit::new(provider.client_id.unwrap_or_default());
        cloud.ca_path = provider.ca_path.map(PathBuf::from);
    } else if i == saved_len {
        cloud.url = TextEdit::default();
        cloud.client_id = TextEdit::default();
        cloud.ca_path = None;
    } else if let Some(preset) = csc::PRESETS.get(i - saved_len - 1) {
        cloud.url = TextEdit::new(preset.url);
        cloud.ca_open = preset.needs_ca_hint;
        cloud.client_id = TextEdit::new(String::new());
        cloud.ca_path = None;
    }
}

fn choose_auth(s: &mut App, i: usize) {
    let st = &mut s.edit.sg.cert;
    let cloud = &mut st.cloud;
    cloud.method = i;
    cloud.client_id_error = None;
    cloud.client_secret_error = None;
    cloud.token_error = None;
    cloud.footer_error = None;
    st.error = None;
}

fn choose_credential(s: &mut App, i: usize) {
    let st = &mut s.edit.sg.cert;
    if i >= st.cloud.choices.len() {
        return;
    }
    let cloud = &mut st.cloud;
    cloud.selected = i;
    cloud.cred_error = None;
    cloud.footer_error = None;
    cloud.pending_save_path = None;
    cloud.clear_approval();
    st.details_error = None;
    st.error = None;
}

fn clear_ca(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    st.cloud.ca_path = None;
    st.cloud.footer_error = None;
    st.error = None;
}

fn pick_ca(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::cert_cloud_ca().into(),
        ..Default::default()
    }
    .filter("PEM, DER", &["pem", "crt", "cer", "der"]);
    crate::files::ask_open(tx, options, |s, paths, _| {
        if let Some(path) = paths.into_iter().next() {
            let st = &mut s.edit.sg.cert;
            st.cloud.ca_path = Some(path);
            st.cloud.footer_error = None;
            st.error = None;
        }
    });
}

fn is_qc_qualifier(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("qc") || lower.contains("qes") || lower.contains("eu_eidas")
}

fn clean_label(label: Option<&str>, fallback: &'static str) -> String {
    let cleaned: String = label
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

fn make_choice(cred: CredentialInfo) -> Choice {
    let mut status = cred.unusable_reason();
    let preview = if status.is_none() {
        match csc::preview_identity(&cred) {
            Ok(identity) => Some(identity),
            Err(error)
                if matches!(
                    error.kind,
                    CscErrorKind::CredentialExpired
                        | CscErrorKind::CredentialRevoked
                        | CscErrorKind::CredentialDisabled
                ) =>
            {
                status = Some(error.kind);
                None
            }
            Err(_) => None,
        }
    } else {
        None
    };
    let (signer, details, fingerprint) = if let Some(identity) = preview {
        let signer = identity.display_name();
        let date: String = identity.expires.chars().take(10).collect();
        let details = t::cert_issuer(identity.issuer_name(), date);
        (signer, details, identity.fingerprint.clone())
    } else {
        let description = cred
            .description
            .clone()
            .filter(|value| !value.trim().is_empty());
        let subject = cred
            .cert
            .subject_dn
            .clone()
            .filter(|value| !value.trim().is_empty());
        let signer = description
            .or(subject)
            .unwrap_or_else(|| cred.credential_id.clone());
        let issuer = cred
            .cert
            .issuer_dn
            .clone()
            .filter(|value| !value.trim().is_empty());
        let date: String = cred
            .cert
            .valid_to
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect();
        let details = match (issuer, date.is_empty()) {
            (Some(issuer), false) => t::cert_issuer(issuer, date),
            (Some(issuer), true) => issuer,
            (None, false) => date,
            (None, true) => cred.credential_id.clone(),
        };
        let fingerprint = cred.cert.serial_number.clone().unwrap_or_default();
        (signer, details, fingerprint)
    };
    let signer_out = if signer.trim().is_empty() {
        cred.credential_id.clone()
    } else {
        signer.clone()
    };
    let mut name = signer_out.clone();
    if !fingerprint.is_empty() {
        let short: String = fingerprint.chars().take(12).collect();
        name = format!("{name} · {short}");
    }
    if let Some(kind) = status {
        name = format!("{name} · {}", status_text(kind));
    }
    Choice {
        cred,
        name,
        signer: signer_out,
        details,
        fingerprint,
        status,
    }
}

fn build_choices(credentials: Vec<CredentialInfo>) -> Vec<Choice> {
    credentials.into_iter().map(make_choice).collect()
}

fn sort_select(mut choices: Vec<Choice>, prefer: Option<&str>) -> (Vec<Choice>, usize) {
    choices.sort_by_key(|choice| choice.status.is_some());
    let selected = prefer
        .and_then(|id| {
            choices
                .iter()
                .position(|choice| choice.cred.credential_id == id && choice.status.is_none())
        })
        .or_else(|| choices.iter().position(|choice| choice.status.is_none()))
        .unwrap_or(0);
    (choices, selected)
}

fn selected_choice(cloud: &State) -> Option<&Choice> {
    if cloud.choices.is_empty() {
        None
    } else {
        cloud
            .choices
            .get(cloud.selected.min(cloud.choices.len() - 1))
    }
}

// classify_error checks description substrings such as "revoked" before the OAuth error code, so
// checking the code and whether the request was a refresh catches revoked refresh tokens.
fn is_session_expired(error: &CscError, from_refresh: bool) -> bool {
    let code = error.code.as_deref().map(str::to_ascii_lowercase);
    error.http_status == Some(401)
        || matches!(
            error.kind,
            CscErrorKind::Unauthorized
                | CscErrorKind::InvalidGrant
                | CscErrorKind::InvalidClient
                | CscErrorKind::AccessDenied
        )
        || (from_refresh && error.kind == CscErrorKind::CredentialRevoked)
        || matches!(
            code.as_deref(),
            Some(
                "invalid_grant"
                    | "invalid_token"
                    | "expired_token"
                    | "unauthorized"
                    | "authentication_error"
                    | "invalid_client"
                    | "unauthorized_client"
            )
        )
}

fn restore_saved_session(
    client: &CscClient,
    base_url: &str,
    endpoints: Option<&OAuth2Endpoints>,
    mut epoch: u64,
    cancel: &AtomicBool,
) -> (Option<RestoredSession>, bool, Option<CscError>) {
    if cancel.load(Ordering::Acquire) {
        return (None, false, None);
    }
    let Ok(Some(saved)) = keychain::load_session(base_url) else {
        return (None, false, None);
    };
    if saved.method == StoredAuthMethod::Browser
        && let Some(refresh) = saved.refresh_token
    {
        let (Some(endpoints), Some(client_id)) = (endpoints, saved.client_id) else {
            return (None, false, None);
        };
        // Never send the refresh token to a different token endpoint than the one it was issued by.
        if saved.token_endpoint.as_deref() != Some(endpoints.token.as_str()) {
            return (None, false, None);
        }
        if cancel.load(Ordering::Acquire) {
            return (None, false, None);
        }
        match client.refresh_token(&endpoints.token, &client_id, None, refresh.as_str()) {
            Ok(token) => {
                let mut keychain_save_failed = false;
                let next_refresh = match token.refresh_token {
                    Some(rotated)
                        if !rotated.is_empty() && rotated.as_str() != refresh.as_str() =>
                    {
                        match StoredSession::browser(
                            client_id.clone(),
                            Some(endpoints.token.as_str().to_owned()),
                            Some(rotated.clone()),
                            token.access_token.clone(),
                        ) {
                            Some(updated) => {
                                match keychain::save_session_if(base_url, &updated, epoch, cancel) {
                                    Ok(Some(new_epoch)) => {
                                        epoch = new_epoch;
                                        keychain_save_failed = false;
                                    }
                                    Ok(None) => keychain_save_failed = false,
                                    Err(_) => keychain_save_failed = true,
                                }
                            }
                            None => keychain_save_failed = true,
                        }
                        rotated
                    }
                    _ => refresh,
                };
                match client.list_credentials(token.access_token.as_str()) {
                    Ok(credentials) => (
                        Some(RestoredSession {
                            access_token: token.access_token,
                            refresh_token: Some(next_refresh),
                            client_id: Some(client_id),
                            choices: build_choices(credentials),
                            method: AuthMethod::Browser,
                            keychain_save_failed,
                        }),
                        false,
                        None,
                    ),
                    Err(error) if is_session_expired(&error, false) => {
                        keychain::delete_session_if_best_effort(base_url, epoch, cancel);
                        (None, true, None)
                    }
                    Err(error) => (None, false, Some(error)),
                }
            }
            Err(error) if is_session_expired(&error, true) => {
                keychain::delete_session_if_best_effort(base_url, epoch, cancel);
                (None, true, None)
            }
            Err(error) => (None, false, Some(error)),
        }
    } else if let Some(access) = saved.access_token {
        let method = match saved.method {
            StoredAuthMethod::Browser => AuthMethod::Browser,
            StoredAuthMethod::Client => AuthMethod::Client,
            StoredAuthMethod::Token => AuthMethod::Token,
        };
        match client.list_credentials(access.as_str()) {
            Ok(credentials) => (
                Some(RestoredSession {
                    access_token: access,
                    refresh_token: None,
                    client_id: saved.client_id,
                    choices: build_choices(credentials),
                    method,
                    keychain_save_failed: false,
                }),
                false,
                None,
            ),
            Err(error) if is_session_expired(&error, false) => {
                keychain::delete_session_if_best_effort(base_url, epoch, cancel);
                (None, true, None)
            }
            Err(error) => (None, false, Some(error)),
        }
    } else {
        (None, false, None)
    }
}

fn reset_to_connect(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    st.job = None;
    st.cloud.leave_session();
    st.menu = None;
    st.error = None;
    st.invalid_url = false;
    st.details_error = None;
    st.fields.clear();
    st.can_certify = false;
}

fn disconnect_action(s: &mut App) {
    let url = {
        let cloud = &s.edit.sg.cert.cloud;
        cloud
            .config
            .as_ref()
            .map(|config| config.base_url.clone())
            .unwrap_or_else(|| cloud.url.text.trim().to_owned())
    };
    reset_to_connect(s);
    if !url.is_empty() {
        keychain::delete_session_async(&url);
    }
}

fn back_details(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    let cloud = &mut st.cloud;
    cloud.pending_save_path = None;
    cloud.step = Step::Details;
    cloud.footer_error = None;
    cloud.cred_error = None;
    cloud.clear_approval();
    st.error = None;
}

fn connect_action(s: &mut App, tx: &mut Tx) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() || st.cloud.busy.is_some() {
        return;
    }
    let raw = st.cloud.url.text.trim().to_owned();
    if raw.is_empty() {
        st.cloud.url_error = Some(t::cert_cloud_url_needed().to_owned());
        tx.focus_when_shown("cert-cloud-url", false);
        return;
    }
    if csc::validate_https_url(&raw, false).is_err() {
        st.cloud.url_error = Some(t::cert_cloud_https_only().to_owned());
        tx.focus_when_shown("cert-cloud-url", false);
        return;
    }
    let ca = st.cloud.ca_path.clone();
    st.cloud.url_error = None;
    st.cloud.footer_error = None;
    st.cloud.session_notice = None;
    st.cloud.busy = Some(BusyOp::Connect);
    st.error = None;
    let cancel = Arc::new(AtomicBool::new(false));
    st.cloud.cancel = Some(cancel.clone());
    let epoch = keychain::session_epoch(&raw);
    let job = move || -> Result<super::Outcome, String> {
        match (|| -> Result<Outcome, CscError> {
            let (client, config, info) = crate::signatures::discover_provider(raw, ca)?;
            let host = csc::normalize_csc_base(config.base_url.as_str(), false)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_default();
            let (endpoints, endpoints_error) = match client.oauth2_endpoints(&info) {
                Ok(endpoints) => (Some(endpoints), None),
                Err(error) => (None, Some(error)),
            };
            let (restored, session_expired, restore_error) = restore_saved_session(
                &client,
                &config.base_url,
                endpoints.as_ref(),
                epoch,
                &cancel,
            );
            Ok(Outcome::Connected(Box::new(Connected {
                config,
                info,
                endpoints,
                endpoints_error,
                host,
                restored,
                session_expired,
                restore_error,
            })))
        })() {
            Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
            Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
        }
    };
    st.work(job);
    if st.job.is_none() {
        st.cloud.busy = None;
        st.cloud.cancel = None;
        if let Some(error) = st.error.take() {
            st.cloud.footer_error = Some(FooterError::plain(error));
        }
    }
}

fn persist_after_sign_in(
    base_url: &str,
    keep_signed_in: bool,
    session: Option<StoredSession>,
    epoch: u64,
    cancel: &AtomicBool,
) -> bool {
    if keep_signed_in {
        match session {
            Some(session) => keychain::save_session_if(base_url, &session, epoch, cancel).is_err(),
            None => true,
        }
    } else {
        keychain::delete_session_if_best_effort(base_url, epoch, cancel);
        false
    }
}

fn sign_in_action(s: &mut App, tx: &mut Tx) {
    let trace = s.trace;
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() || st.cloud.busy.is_some() {
        return;
    }
    let Some(config) = st.cloud.config.clone() else {
        return;
    };
    let keep_signed_in = st.cloud.keep_signed_in;
    let base_url = config.base_url.clone();
    let epoch = keychain::session_epoch(&base_url);
    let method = current_method(&st.cloud);
    let client_id = st.cloud.client_id.text.trim().to_owned();
    let client_secret_text = Zeroizing::new(st.cloud.client_secret.text.clone());
    st.cloud.client_id_error = None;
    st.cloud.client_secret_error = None;
    st.cloud.token_error = None;
    st.cloud.footer_error = None;
    st.cloud.session_notice = None;
    st.error = None;
    match method {
        AuthMethod::Browser => {
            if client_id.is_empty() {
                st.cloud.client_id_error = Some(t::cert_cloud_client_id_needed().to_owned());
                tx.focus_when_shown("cert-cloud-client-id", false);
                return;
            }
            let Some(endpoints) = st.cloud.endpoints.clone() else {
                let error = st
                    .cloud
                    .endpoints_error
                    .clone()
                    .unwrap_or_else(|| CscError::new(CscErrorKind::Protocol, ""));
                st.cloud.footer_error = Some(FooterError::csc(error));
                return;
            };
            let listener = match LoopbackListener::bind() {
                Ok(listener) => listener,
                Err(error) => {
                    st.cloud.footer_error = Some(FooterError::csc(error));
                    return;
                }
            };
            let pkce = match Pkce::generate() {
                Ok(pkce) => pkce,
                Err(error) => {
                    st.cloud.footer_error = Some(FooterError::csc(error));
                    return;
                }
            };
            let redirect_uri = listener.redirect_uri();
            let url = build_authorize_url(
                &endpoints.authorize,
                &client_id,
                &redirect_uri,
                &pkce,
                None,
                None,
            );
            let url_str = url.to_string();
            let cancel = Arc::new(AtomicBool::new(false));
            st.cloud.pending_url = Some(url_str.clone());
            st.cloud.copied = false;
            st.cloud.cancel = Some(cancel.clone());
            st.cloud.busy = Some(BusyOp::SignIn);
            crate::open_url::open(&url_str, trace);
            let token_url = endpoints.token.clone();
            let timeout = config.approval_timeout;
            let client_secret = (!client_secret_text.is_empty()).then_some(client_secret_text);
            let job = move || -> Result<super::Outcome, String> {
                match (|| -> Result<Outcome, CscError> {
                    let code = listener.wait_for_code(&pkce.state, timeout, &cancel)?;
                    let client = CscClient::new(config)?;
                    let token = client.exchange_code(
                        &token_url,
                        &client_id,
                        client_secret.as_ref().map(|value| value.as_str()),
                        code.as_str(),
                        &redirect_uri,
                        &pkce.verifier,
                    )?;
                    let credentials = client.list_credentials(token.access_token.as_str())?;
                    let choices = build_choices(credentials);
                    let session = keep_signed_in
                        .then(|| {
                            // Never persist client_secret; when one was supplied, store only the
                            // access token so reconnect does not fail refresh with invalid_client.
                            StoredSession::browser(
                                client_id.clone(),
                                Some(token_url.as_str().to_owned()),
                                client_secret
                                    .is_none()
                                    .then(|| token.refresh_token.clone())
                                    .flatten(),
                                token.access_token.clone(),
                            )
                        })
                        .flatten();
                    let keychain_save_failed =
                        persist_after_sign_in(&base_url, keep_signed_in, session, epoch, &cancel);
                    Ok(Outcome::SignedIn {
                        access_token: token.access_token,
                        refresh_token: token.refresh_token,
                        choices,
                        method: AuthMethod::Browser,
                        keychain_save_failed,
                    })
                })() {
                    Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
                    Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
                }
            };
            st.work(job);
            if st.job.is_none() {
                st.cloud.busy = None;
                st.cloud.cancel = None;
                st.cloud.pending_url = None;
                if let Some(error) = st.error.take() {
                    st.cloud.footer_error = Some(FooterError::plain(error));
                }
            }
        }
        AuthMethod::Client => {
            if client_id.is_empty() {
                st.cloud.client_id_error = Some(t::cert_cloud_client_id_needed().to_owned());
                tx.focus_when_shown("cert-cloud-client-id", false);
                return;
            }
            if client_secret_text.trim().is_empty() {
                st.cloud.client_secret_error =
                    Some(t::cert_cloud_client_secret_needed().to_owned());
                tx.focus_when_shown("cert-cloud-client-secret", false);
                return;
            }
            let Some(endpoints) = st.cloud.endpoints.clone() else {
                let error = st
                    .cloud
                    .endpoints_error
                    .clone()
                    .unwrap_or_else(|| CscError::new(CscErrorKind::Protocol, ""));
                st.cloud.footer_error = Some(FooterError::csc(error));
                return;
            };
            st.cloud.busy = Some(BusyOp::SignIn);
            let cancel = Arc::new(AtomicBool::new(false));
            st.cloud.cancel = Some(cancel.clone());
            let token_url = endpoints.token.clone();
            let job = move || -> Result<super::Outcome, String> {
                match (|| -> Result<Outcome, CscError> {
                    let client = CscClient::new(config)?;
                    let token = client.client_credentials(
                        &token_url,
                        &client_id,
                        client_secret_text.as_str(),
                        Some("service"),
                    )?;
                    let credentials = client.list_credentials(token.access_token.as_str())?;
                    let choices = build_choices(credentials);
                    let session = keep_signed_in
                        .then(|| StoredSession::client(client_id.clone(), token.access_token.clone()))
                        .flatten();
                    let keychain_save_failed =
                        persist_after_sign_in(&base_url, keep_signed_in, session, epoch, &cancel);
                    Ok(Outcome::SignedIn {
                        access_token: token.access_token,
                        refresh_token: token.refresh_token,
                        choices,
                        method: AuthMethod::Client,
                        keychain_save_failed,
                    })
                })() {
                    Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
                    Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
                }
            };
            st.work(job);
            if st.job.is_none() {
                st.cloud.busy = None;
                st.cloud.cancel = None;
                if let Some(error) = st.error.take() {
                    st.cloud.footer_error = Some(FooterError::plain(error));
                }
            }
        }
        AuthMethod::Token => {
            let token = Zeroizing::new(st.cloud.token_input.text.trim().to_owned());
            if token.is_empty() {
                st.cloud.token_error = Some(t::cert_cloud_token_needed().to_owned());
                tx.focus_when_shown("cert-cloud-token", false);
                return;
            }
            st.cloud.token_input.text.zeroize();
            st.cloud.token_input = TextEdit::default();
            st.cloud.busy = Some(BusyOp::SignIn);
            let cancel = Arc::new(AtomicBool::new(false));
            st.cloud.cancel = Some(cancel.clone());
            let job = move || -> Result<super::Outcome, String> {
                match (|| -> Result<Outcome, CscError> {
                    let client = CscClient::new(config)?;
                    let credentials = client.list_credentials(token.as_str())?;
                    let choices = build_choices(credentials);
                    let session = keep_signed_in
                        .then(|| StoredSession::token(token.clone()))
                        .flatten();
                    let keychain_save_failed =
                        persist_after_sign_in(&base_url, keep_signed_in, session, epoch, &cancel);
                    Ok(Outcome::SignedIn {
                        access_token: token,
                        refresh_token: None,
                        choices,
                        method: AuthMethod::Token,
                        keychain_save_failed,
                    })
                })() {
                    Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
                    Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
                }
            };
            st.work(job);
            if st.job.is_none() {
                st.cloud.busy = None;
                st.cloud.cancel = None;
                if let Some(error) = st.error.take() {
                    st.cloud.footer_error = Some(FooterError::plain(error));
                }
            }
        }
    }
}

fn refresh_action(s: &mut App, _tx: &mut Tx) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() || st.cloud.busy.is_some() {
        return;
    }
    let Some(config) = st.cloud.config.clone() else {
        return;
    };
    let Some(token) = st.cloud.access_token.clone() else {
        return;
    };
    st.cloud.footer_error = None;
    st.cloud.busy = Some(BusyOp::Refresh);
    st.error = None;
    let job = move || -> Result<super::Outcome, String> {
        match (|| -> Result<Outcome, CscError> {
            let client = CscClient::new(config)?;
            let credentials = client.list_credentials(token.as_str())?;
            let choices = build_choices(credentials);
            Ok(Outcome::Refreshed { choices })
        })() {
            Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
            Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
        }
    };
    st.work(job);
    if st.job.is_none() {
        st.cloud.busy = None;
        if let Some(error) = st.error.take() {
            st.cloud.footer_error = Some(FooterError::plain(error));
        }
    }
}

fn details_action(s: &mut App, tx: &mut Tx) {
    let Some((id, revision, stem)) = s.tab().map(|tab| {
        (
            tab.id,
            tab.edit.rev(),
            tab.path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        )
    }) else {
        return;
    };
    let (signer, needs_pos, invalid_timestamp) = {
        let st = &mut s.edit.sg.cert;
        if st.tab != Some(id) || st.job.is_some() || st.cloud.busy.is_some() {
            return;
        }
        if st.revision != revision {
            st.cloud.footer_error = Some(FooterError::plain(t::cert_changed().to_string()));
            st.error = Some(t::cert_changed().to_string());
            return;
        }
        let Some(choice) = selected_choice(&st.cloud) else {
            return;
        };
        let status = choice.status;
        let signer = choice.signer.clone();
        if let Some(kind) = status {
            st.cloud.cred_error = Some(error_text(kind).to_owned());
            st.cloud.footer_error = None;
            tx.focus_when_shown("cert-cloud-cred", false);
            return;
        }
        st.cloud.cred_error = None;
        let needs_pos = st.needs_position();
        let invalid_timestamp =
            st.timestamp && st.custom && !TimestampServer::valid_url(st.url.text.trim());
        if invalid_timestamp {
            st.invalid_url = true;
            st.error = None;
        }
        (signer, needs_pos, invalid_timestamp)
    };
    if invalid_timestamp {
        tx.focus_when_shown("cert-url", false);
        return;
    }
    if needs_pos {
        begin_placement(s, tx, &signer);
        return;
    }
    let options = FileDialogOptions {
        title: t::cert_title().into(),
        file_name: Some(t::cert_filename(stem)),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s, path, tx| {
        let Some(tab) = s.tab().filter(|tab| tab.id == id) else {
            return;
        };
        if tab.edit.rev() != revision {
            let st = &mut s.edit.sg.cert;
            st.cloud.footer_error = Some(FooterError::plain(t::cert_changed().to_string()));
            st.error = Some(t::cert_changed().to_string());
            return;
        }
        let st = &mut s.edit.sg.cert;
        if st.tab != Some(id)
            || st.job.is_some()
            || st.source != Provider::Cloud
            || st.cloud.step != Step::Details
        {
            return;
        }
        st.cloud.pending_save_path = Some(path);
        st.cloud.step = Step::Approve;
        st.cloud.footer_error = None;
        st.cloud.cred_error = None;
        st.cloud.clear_approval();
        st.error = None;
        let focus = selected_choice(&st.cloud).map_or("", |choice| {
            if choice.cred.needs_pin() {
                "cert-cloud-pin"
            } else if choice.cred.needs_otp() {
                "cert-cloud-otp"
            } else {
                ""
            }
        });
        if !focus.is_empty() {
            tx.focus_when_shown(focus, false);
        }
    });
}

fn sign_action(s: &mut App, tx: &mut Tx) {
    let Some((id, revision)) = s.tab().map(|tab| (tab.id, tab.edit.rev())) else {
        return;
    };
    let (path, cred, pin, otp) = {
        let st = &mut s.edit.sg.cert;
        if st.job.is_some() || st.cloud.busy.is_some() || st.tab != Some(id) {
            return;
        }
        if st.revision != revision {
            st.cloud.footer_error = Some(FooterError::plain(t::cert_changed().to_string()));
            st.error = Some(t::cert_changed().to_string());
            return;
        }
        let Some(path) = st.cloud.pending_save_path.clone() else {
            return;
        };
        let Some(choice) = selected_choice(&st.cloud) else {
            return;
        };
        let cred = choice.cred.clone();
        if let Some(kind) = choice.status {
            st.cloud.footer_error = Some(FooterError::csc(CscError::new(kind, "")));
            return;
        }
        if cred.needs_pin() && st.cloud.pin.text.trim().is_empty() {
            st.cloud.pin_error = Some(t::cert_cloud_pin_needed().to_owned());
            tx.focus_when_shown("cert-cloud-pin", false);
            return;
        }
        if cred.needs_otp() && st.cloud.otp.text.trim().is_empty() {
            st.cloud.otp_error = Some(t::cert_cloud_otp_needed().to_owned());
            tx.focus_when_shown("cert-cloud-otp", false);
            return;
        }
        if matches!(cred.auth.mode, AuthMode::OAuth2Code) {
            if st.cloud.client_id.text.trim().is_empty() {
                st.cloud.footer_error = Some(FooterError::csc(CscError::new(
                    CscErrorKind::InvalidClient,
                    "",
                )));
                return;
            }
            if st.cloud.endpoints.is_none() {
                let error = st
                    .cloud
                    .endpoints_error
                    .clone()
                    .unwrap_or_else(|| CscError::new(CscErrorKind::Protocol, ""));
                st.cloud.footer_error = Some(FooterError::csc(error));
                return;
            }
        }
        let pin =
            (!st.cloud.pin.text.is_empty()).then(|| Zeroizing::new(st.cloud.pin.text.clone()));
        let otp =
            (!st.cloud.otp.text.is_empty()).then(|| Zeroizing::new(st.cloud.otp.text.clone()));
        st.cloud.clear_pin();
        st.cloud.clear_otp();
        st.cloud.footer_error = None;
        st.cloud.cred_error = None;
        st.error = None;
        (path, cred, pin, otp)
    };
    let (
        config,
        info,
        endpoints,
        token,
        client_id,
        client_secret,
        sig,
        placement,
        certify,
        crls,
        archive,
        reason,
        location,
        show_details,
        timestamp_url,
        root,
    ) = {
        let Some(config) = s.edit.sg.cert.cloud.config.clone() else {
            return;
        };
        let Some(info) = s.edit.sg.cert.cloud.info.clone() else {
            return;
        };
        let Some(token) = s.edit.sg.cert.cloud.access_token.clone() else {
            return;
        };
        let endpoints = s.edit.sg.cert.cloud.endpoints.clone();
        let client_id = s.edit.sg.cert.cloud.client_id.text.trim().to_owned();
        let client_secret = s
            .edit
            .sg
            .cert
            .cloud
            .sign_secret
            .as_ref()
            .map(|secret| Zeroizing::new(secret.to_string()));
        let sg = &s.edit.sg;
        let st = &sg.cert;
        let sig = st
            .artwork
            .checked_sub(1)
            .and_then(|i| sg.library.as_ref()?.get(i))
            .map(|art| art.sig.clone());
        let placement = if st.field > 0 {
            Placement::Field(st.fields[st.field - 1].clone())
        } else if let Some((page, rect)) = st.placed {
            Placement::New { page, rect }
        } else {
            Placement::Invisible
        };
        let certify = st.certify;
        let crls = st.crls.clone();
        let archive = st.archive;
        let reason = st.reason.text.clone();
        let location = st.location.text.clone();
        let show_details = st.show_details;
        let timestamp_url = st.timestamp.then(|| {
            if st.custom {
                st.url.text.trim()
            } else {
                TimestampServer::DIGICERT_URL
            }
            .to_owned()
        });
        let root = if st.custom { st.root.clone() } else { None };
        (
            config,
            info,
            endpoints,
            token,
            client_id,
            client_secret,
            sig,
            placement,
            certify,
            crls,
            archive,
            reason,
            location,
            show_details,
            timestamp_url,
            root,
        )
    };
    let Some(doc) = signing_document(s) else {
        let st = &mut s.edit.sg.cert;
        if let Some(error) = st.error.take() {
            st.cloud.footer_error = Some(FooterError::plain(error));
        }
        return;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let (link_rx, slot) = if matches!(cred.auth.mode, AuthMode::OAuth2Code) {
        let Some(endpoints) = endpoints else { return };
        let (link_tx, link_rx) = mpsc::channel::<String>();
        let link_tx = Arc::new(Mutex::new(link_tx));
        let authorize_url = endpoints.authorize.clone();
        let token_url = endpoints.token.clone();
        let credential_id = cred.credential_id.clone();
        let callback_config = config.clone();
        let callback_client_id = client_id.clone();
        let callback_secret = client_secret
            .as_ref()
            .map(|value| Zeroizing::new(value.to_string()));
        let callback_cancel = cancel.clone();
        let timeout = config.approval_timeout;
        let callback = move |hash: &[u8], hash_oid: &str| -> Result<Zeroizing<String>, CscError> {
            let listener = LoopbackListener::bind()?;
            let pkce = Pkce::generate()?;
            let redirect_uri = listener.redirect_uri();
            let hashes = [hash];
            let params = CredentialScopeParams {
                credential_id: &credential_id,
                num_signatures: 1,
                hashes: &hashes,
                hash_algorithm_oid: hash_oid,
                description: None,
            };
            let url = build_authorize_url(
                &authorize_url,
                &callback_client_id,
                &redirect_uri,
                &pkce,
                Some(&params),
                None,
            );
            if let Ok(tx) = link_tx.lock() {
                let _ = tx.send(url.to_string());
            }
            crate::boot::wake();
            let code = listener.wait_for_code(&pkce.state, timeout, &callback_cancel)?;
            if callback_cancel.load(Ordering::Acquire) {
                return Err(CscError::new(CscErrorKind::Cancelled, ""));
            }
            let client = CscClient::new(callback_config.clone())?;
            let token = client.exchange_code(
                &token_url,
                &callback_client_id,
                callback_secret.as_ref().map(|value| value.as_str()),
                code.as_str(),
                &redirect_uri,
                &pkce.verifier,
            )?;
            if callback_cancel.load(Ordering::Acquire) {
                return Err(CscError::new(CscErrorKind::Cancelled, ""));
            }
            Ok(token.access_token)
        };
        (
            Some(link_rx),
            CscAuthSlot::new(CscSignAuth::OAuth2(Arc::new(callback))),
        )
    } else {
        let auth = CscSignAuth::Explicit {
            pin,
            otp,
            description: None,
            cancel: cancel.clone(),
        };
        (None, CscAuthSlot::new(auth))
    };
    {
        let st = &mut s.edit.sg.cert;
        let cloud = &mut st.cloud;
        cloud.busy = Some(BusyOp::Sign);
        cloud.cancel = Some(cancel);
        cloud.link_rx = link_rx;
        cloud.pending_url = None;
        cloud.copied = false;
    }
    let slot_worker = slot.clone();
    let st = &mut s.edit.sg.cert;
    let job = move || {
        (|| -> Result<super::Outcome, String> {
            let client = match CscClient::new(config.clone()) {
                Ok(client) => client,
                Err(error) => return Ok(super::Outcome::Cloud(Outcome::SignFailed(error))),
            };
            let identity =
                match client.identity_with_auth_slot(token, &info, &cred, slot_worker.clone()) {
                    Ok(identity) => identity,
                    Err(error) => return Ok(super::Outcome::Cloud(Outcome::SignFailed(error))),
                };
            let timestamp = match timestamp_url
                .map(|url| TimestampServer::new(&url, root.as_deref()))
                .transpose()
            {
                Ok(timestamp) => timestamp,
                Err(error) => {
                    return Ok(super::Outcome::Cloud(Outcome::SignFailedPlain(
                        error.to_string(),
                    )));
                }
            };
            let long_term = if timestamp.is_some() && !crls.is_empty() {
                match read_crls(&crls) {
                    Ok(lists) => Some(LongTerm {
                        crls: lists,
                        ocsps: vec![],
                        archive,
                    }),
                    Err(error) => {
                        return Ok(super::Outcome::Cloud(Outcome::SignFailedPlain(error)));
                    }
                }
            } else {
                None
            };
            let options = Options {
                certify,
                pkcs7: false,
                long_term: long_term.as_ref(),
                identity: &identity,
                pin: None,
                timestamp: timestamp.as_ref(),
                placement,
                appearance: sig.as_ref(),
                reason: &reason,
                location: &location,
                contact: "",
                show_details,
            };
            match certificate::sign_copy(doc, &path, options) {
                Ok(_) => Ok(super::Outcome::Signed(path)),
                Err(error) => {
                    if let Some(error) = slot_worker.take_error() {
                        Ok(super::Outcome::Cloud(Outcome::SignFailed(error)))
                    } else {
                        Ok(super::Outcome::Cloud(Outcome::SignFailedPlain(
                            error.to_string(),
                        )))
                    }
                }
            }
        })()
    };
    st.work(job);
    if st.job.is_none() {
        st.cloud.busy = None;
        st.cloud.cancel = None;
        st.cloud.pending_url = None;
        if let Some(error) = st.error.take() {
            st.cloud.footer_error = Some(FooterError::plain(error));
        }
    }
}

fn send_otp_action(s: &mut App, _tx: &mut Tx) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() || st.cloud.busy.is_some() {
        return;
    }
    let Some(config) = st.cloud.config.clone() else {
        return;
    };
    let Some(info) = st.cloud.info.clone() else {
        return;
    };
    let Some(token) = st.cloud.access_token.clone() else {
        return;
    };
    let Some(choice) = selected_choice(&st.cloud) else {
        return;
    };
    let credential_id = choice.cred.credential_id.clone();
    let object_id = choice
        .cred
        .otp_object()
        .map(|object| object.id.clone())
        .filter(|id| !id.is_empty());
    st.cloud.otp_error = None;
    st.cloud.footer_error = None;
    st.cloud.busy = Some(BusyOp::SendOtp);
    st.error = None;
    let job = move || -> Result<super::Outcome, String> {
        match (|| -> Result<Outcome, CscError> {
            let client = CscClient::new(config)?;
            client.request_otp(
                token.as_str(),
                &info,
                credential_id.as_str(),
                object_id.as_deref(),
            )?;
            Ok(Outcome::OtpSent)
        })() {
            Ok(outcome) => Ok(super::Outcome::Cloud(outcome)),
            Err(error) => Ok(super::Outcome::Cloud(Outcome::Failed { error })),
        }
    };
    st.work(job);
    if st.job.is_none() {
        st.cloud.busy = None;
        if let Some(error) = st.error.take() {
            st.cloud.footer_error = Some(FooterError::plain(error));
        }
    }
}

fn sign_in_again_action(s: &mut App) {
    let st = &mut s.edit.sg.cert;
    if st.job.is_some() {
        return;
    }
    let cloud = &mut st.cloud;
    cloud.resume_credential = cloud
        .choices
        .get(cloud.selected)
        .map(|choice| choice.cred.credential_id.clone());
    cloud.access_token = None;
    cloud.refresh_token = None;
    cloud.sign_secret = None;
    cloud.choices.clear();
    cloud.selected = 0;
    cloud.step = Step::SignIn;
    cloud.footer_error = None;
    cloud.cred_error = None;
    cloud.client_id_error = None;
    cloud.client_secret_error = None;
    cloud.token_error = None;
    cloud.clear_approval();
    cloud.pending_url = None;
    cloud.copied = false;
    cloud.link_rx = None;
    cloud.cancel = None;
    cloud.busy = None;
    cloud.keep_signed_in = false;
    cloud.session_notice = None;
    st.details_error = None;
    st.error = None;
}

fn toggle_error_details(s: &mut App) {
    if let Some(error) = &mut s.edit.sg.cert.cloud.footer_error {
        error.details_open = !error.details_open;
    }
}

fn cancel_wait_action(s: &mut App) {
    s.edit.sg.cert.cloud.cancel_wait();
}

fn apply_document_fields(s: &mut App) {
    let Some(doc) = signing_document(s) else {
        return;
    };
    let fields = certificate::unsigned_fields(&doc);
    let can_certify = !doc.is_signed();
    let st = &mut s.edit.sg.cert;
    if let Some(name) = &st.target {
        let Some(i) = fields.iter().position(|field| field == name) else {
            let message = t::cert_changed().to_string();
            st.cloud.footer_error = Some(FooterError::plain(message.clone()));
            st.error = Some(message);
            return;
        };
        st.field = i + 1;
    }
    st.fields = fields;
    st.can_certify = can_certify;
}

pub(super) fn poll_link(s: &mut App) -> bool {
    let trace = s.trace;
    let st = &mut s.edit.sg.cert;
    if st.source != Provider::Cloud {
        return false;
    }
    let received = st.cloud.link_rx.as_ref().and_then(|rx| rx.try_recv().ok());
    if let Some(url) = received {
        st.cloud.pending_url = Some(url.clone());
        st.cloud.copied = false;
        st.cloud.link_rx = None;
        crate::open_url::open(&url, trace);
        true
    } else {
        false
    }
}

pub(super) fn on_outcome(s: &mut App, outcome: Outcome, tab: Option<u64>) {
    let op = {
        let st = &mut s.edit.sg.cert;
        let op = st.cloud.busy.take();
        st.cloud.cancel = None;
        st.cloud.link_rx = None;
        st.cloud.pending_url = None;
        st.cloud.copied = false;
        op
    };
    match outcome {
        Outcome::Connected(connected) => {
            let Connected {
                config,
                info,
                endpoints,
                endpoints_error,
                host,
                restored,
                session_expired,
                restore_error,
            } = *connected;
            let restored = {
                let st = &mut s.edit.sg.cert;
                let cloud = &mut st.cloud;
                cloud.config = Some(config);
                cloud.info = Some(info);
                cloud.endpoints = endpoints;
                cloud.endpoints_error = endpoints_error;
                cloud.host = host;
                cloud.method = 0;
                cloud.access_token = None;
                cloud.refresh_token = None;
                cloud.sign_secret = None;
                cloud.choices.clear();
                cloud.selected = 0;
                cloud.keep_signed_in = false;
                cloud.resume_credential = None;
                cloud.pending_save_path = None;
                cloud.client_id_error = None;
                cloud.client_secret_error = None;
                cloud.token_error = None;
                cloud.cred_error = None;
                cloud.footer_error = None;
                cloud.clear_approval();
                cloud.session_notice = None;
                st.error = None;
                if let Some(restored) = restored {
                    let methods = cloud
                        .info
                        .as_ref()
                        .map(auth_methods)
                        .unwrap_or_default();
                    cloud.method = methods
                        .iter()
                        .position(|method| *method == restored.method)
                        .unwrap_or(0);
                    if let Some(cid) = restored.client_id {
                        cloud.client_id = TextEdit::new(cid);
                    }
                    let (choices, selected) = sort_select(restored.choices, None);
                    cloud.access_token = Some(restored.access_token);
                    cloud.refresh_token = restored.refresh_token;
                    cloud.sign_secret = None;
                    cloud.choices = choices;
                    cloud.selected = selected;
                    cloud.step = Step::Details;
                    cloud.footer_error = None;
                    cloud.session_notice = restored
                        .keychain_save_failed
                        .then_some(SessionNotice::KeychainUnavailable);
                    true
                } else {
                    cloud.step = Step::SignIn;
                    cloud.session_notice = session_expired.then_some(SessionNotice::Expired);
                    cloud.footer_error = restore_error.map(FooterError::csc);
                    false
                }
            };
            if restored {
                apply_document_fields(s);
            }
        }
        Outcome::SignedIn {
            access_token,
            refresh_token,
            choices,
            method,
            keychain_save_failed,
        } => {
            let prefer = { s.edit.sg.cert.cloud.resume_credential.take() };
            let (choices, selected) = sort_select(choices, prefer.as_deref());
            {
                let st = &mut s.edit.sg.cert;
                let cloud = &mut st.cloud;
                cloud.access_token = Some(access_token);
                cloud.refresh_token = refresh_token;
                cloud.choices = choices;
                cloud.selected = selected;
                cloud.footer_error = None;
                cloud.keep_signed_in = false;
                cloud.session_notice = keychain_save_failed
                    .then_some(SessionNotice::KeychainUnavailable);
                cloud.client_id_error = None;
                cloud.client_secret_error = None;
                cloud.token_error = None;
                cloud.cred_error = None;
                cloud.clear_approval();
                match method {
                    AuthMethod::Browser => {
                        cloud.sign_secret = (!cloud.client_secret.text.is_empty())
                            .then(|| Zeroizing::new(cloud.client_secret.text.clone()));
                    }
                    _ => cloud.sign_secret = None,
                }
                cloud.client_secret.text.zeroize();
                cloud.client_secret = TextEdit::default();
                cloud.token_input.text.zeroize();
                cloud.token_input = TextEdit::default();
                if cloud.pending_save_path.is_some() && !cloud.choices.is_empty() {
                    cloud.step = Step::Approve;
                } else {
                    cloud.step = Step::Details;
                    if cloud.choices.is_empty() {
                        cloud.pending_save_path = None;
                    }
                }
                st.error = None;
            }
            let provider = {
                let cloud = &s.edit.sg.cert.cloud;
                let name = provider_name(cloud);
                let url = cloud.url.text.trim().to_owned();
                let client_id = {
                    let value = cloud.client_id.text.trim();
                    (!value.is_empty()).then(|| value.to_owned())
                };
                let ca_path = cloud
                    .ca_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned());
                SavedProvider {
                    name,
                    url,
                    client_id,
                    ca_path,
                }
            };
            remember_provider(s.dirs.as_ref(), provider.clone());
            let saved = saved_providers(s.dirs.as_ref());
            {
                let st = &mut s.edit.sg.cert;
                st.cloud.saved = saved;
                if let Some(i) = st
                    .cloud
                    .saved
                    .iter()
                    .position(|item| item.url == provider.url)
                {
                    st.cloud.provider = i;
                }
            }
            apply_document_fields(s);
        }
        Outcome::Refreshed { choices } => {
            let prefer = {
                let cloud = &s.edit.sg.cert.cloud;
                selected_choice(cloud).map(|choice| choice.cred.credential_id.clone())
            };
            let (choices, selected) = sort_select(choices, prefer.as_deref());
            {
                let st = &mut s.edit.sg.cert;
                let cloud = &mut st.cloud;
                cloud.choices = choices;
                cloud.selected = selected;
                cloud.cred_error = None;
                cloud.footer_error = None;
                st.error = None;
            }
            apply_document_fields(s);
        }
        Outcome::OtpSent => {
            let st = &mut s.edit.sg.cert;
            st.cloud.otp_sent = true;
            st.cloud.otp_error = None;
            st.cloud.footer_error = None;
            st.error = None;
        }
        Outcome::Failed { error } => {
            let cancelled = error.kind == CscErrorKind::Cancelled;
            let st = &mut s.edit.sg.cert;
            match op {
                Some(BusyOp::Sign) => {
                    if cancelled {
                        st.cloud.footer_error = None;
                    } else {
                        st.cloud.footer_error = Some(FooterError::csc(error));
                    }
                }
                _ => {
                    if !cancelled {
                        st.cloud.footer_error = Some(FooterError::csc(error));
                    }
                }
            }
        }
        Outcome::SignFailed(error) => {
            let kind = error.kind;
            let message = error_text(kind).to_owned();
            {
                let st = &mut s.edit.sg.cert;
                let cloud = &mut st.cloud;
                match kind {
                    CscErrorKind::InvalidPin | CscErrorKind::PinLocked => {
                        cloud.clear_pin();
                        cloud.pin_error = Some(message.clone());
                        cloud.footer_error = None;
                    }
                    CscErrorKind::InvalidOtp | CscErrorKind::OtpExpired => {
                        cloud.clear_otp();
                        cloud.otp_error = Some(message.clone());
                        cloud.footer_error = None;
                    }
                    CscErrorKind::Cancelled => {
                        cloud.footer_error = None;
                    }
                    _ => {
                        cloud.footer_error = Some(FooterError::csc(error));
                    }
                }
                st.error = if kind == CscErrorKind::Cancelled {
                    None
                } else {
                    Some(message)
                };
            }
            if s.edit.sg.cert.tab != tab && s.edit.sg.cert.error.is_some() {
                super::keep_retry(s);
            }
        }
        Outcome::SignFailedPlain(message) => {
            let text = t::cert_failure(message);
            {
                let st = &mut s.edit.sg.cert;
                st.cloud.footer_error = Some(FooterError::plain(text.clone()));
                st.error = Some(text);
            }
            if s.edit.sg.cert.tab != tab {
                super::keep_retry(s);
            }
        }
    }
}

fn privacy(k: &Kit) -> El {
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .help(t::cert_cloud_privacy())
        .child(rune::icon(&ic::LOCK, 14.0).color(k.c.icon_muted))
        .child(hint(t::cert_cloud_digest(), k).grow(1.0).min_w(0.0))
}

fn progress(step: Step, k: &Kit) -> El {
    let (n, label) = match step {
        Step::Connect => (1, t::cert_cloud_connect()),
        Step::SignIn => (2, t::cert_cloud_sign_in()),
        Step::Details => (3, t::cert_pick()),
        Step::Approve => (4, t::cert_cloud_approve_title()),
    };
    row()
        .key("cert-cloud-progress")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(t::cert_cloud())
                .font(k.ty.small_medium)
                .color(k.c.text_muted),
        )
        .child(text("·").font(k.ty.small).color(k.c.text_muted))
        .child(text(label).font(k.ty.small_medium).color(k.c.text_strong))
        .child(el().grow(1.0))
        .child(
            text(format!("{n} / 4"))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .dir(Direction::Ltr),
        )
        .child(row().gap(3.0).children((1..=4).map(|i| {
            el().size(14.0, 3.0).radius(1.5).fill(if i <= n {
                k.c.bg_accent
            } else {
                k.c.border_base
            })
        })))
}

fn account_row(cloud: &State, k: &Kit) -> El {
    let name = provider_name(cloud);
    let host = cloud.host.clone();
    row()
        .key("cert-cloud-account")
        .padding(12.0)
        .radius(10.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_muted)
        .child(rune::icon(&ic::SHIELD, 20.0).color(k.c.icon_muted))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(name)
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .truncate_middle()
                        .w_full(),
                )
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(5.0)
                        .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.success.fg))
                        .child(
                            text(host)
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .dir(Direction::Ltr)
                                .truncate_middle()
                                .min_w(0.0)
                                .shrink(),
                        ),
                ),
        )
        .child(
            Button::new(t::cert_cloud_disconnect())
                .variant(ButtonVariant::Outline)
                .on_press(disconnect_action)
                .build(k)
                .key("cert-cloud-disconnect"),
        )
}

pub(super) fn source_body(s: &App, k: &Kit, layer: &mut Vec<El>, outer: El) -> El {
    let mut body = super::card(k);
    let st = &s.edit.sg.cert;
    let cloud = &st.cloud;
    let labels = provider_labels(cloud);
    let index = cloud.provider.min(labels.len().saturating_sub(1));
    let provider = Picker {
        key: "cert-cloud-provider",
        label: t::cert_cloud_provider(),
        values: labels,
        index,
    };
    body = body.child(provider.build(st, k, layer, choose_provider));
    let url_input = TextInput::new(&cloud.url)
        .label(t::cert_cloud_url())
        .placeholder(t::cert_cloud_url_placeholder())
        .dir(Direction::Ltr)
        .autocorrect(false)
        .spellcheck(false)
        .invalid(cloud.url_error.is_some())
        .width(None)
        .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.url)
        .on_change(|s: &mut App, _: &mut Tx| {
            let st = &mut s.edit.sg.cert;
            st.cloud.provider = st.cloud.saved.len();
            st.cloud.url_error = None;
            st.cloud.footer_error = None;
            st.error = None;
        })
        .on_submit(connect_action);
    body = body.child(
        Field::new()
            .label(t::cert_cloud_url())
            .control(url_input.build(k).key("cert-cloud-url"))
            .build(k)
            .key("cert-cloud-url-row"),
    );
    if let Some(error) = &cloud.url_error {
        body = body
            .child(crate::chrome::inline_error("cert-cloud-url-error", error.clone(), k).w_full());
    }
    if cloud.ca_open || cloud.ca_path.is_some() {
        let ca = optional_file(
            k,
            "cert-cloud-ca",
            t::cert_cloud_ca_choose(),
            cloud.ca_path.as_deref(),
            pick_ca,
            clear_ca,
        );
        body = body.child(
            Field::new()
                .label(t::cert_cloud_ca())
                .control(ca)
                .build(k)
                .key("cert-cloud-ca-row"),
        );
    } else {
        body = body.child(super::ca_disclosure(k, "cert-cloud-ca-open", |s| {
            s.edit.sg.cert.cloud.ca_open = true
        }));
    }
    outer
        .child(progress(Step::Connect, k))
        .child(body)
        .child(privacy(k))
}

fn session_notice(key: &str, words: &str, k: &Kit) -> El {
    row()
        .key(key)
        .role("status")
        .w_full()
        .gap(6.0)
        .items_start()
        .child(rune::icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(k.c.icon_muted))
        .child(
            text(words.to_owned())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .mt(1.0),
        )
}

fn sign_in_body(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.sg.cert;
    let cloud = &st.cloud;
    let Some(info) = &cloud.info else {
        return col()
            .key("cert-cloud-sign-in")
            .w_full()
            .gap(12.0)
            .child(account_row(cloud, k));
    };
    let methods = auth_methods(info);
    let method_idx = if methods.is_empty() {
        0
    } else {
        cloud.method.min(methods.len() - 1)
    };
    let method = methods
        .get(method_idx)
        .copied()
        .unwrap_or(AuthMethod::Token);
    let mut body = super::card(k).key("cert-cloud-sign-in");
    if cloud.session_notice == Some(SessionNotice::Expired) {
        body = body.child(session_notice(
            "cert-cloud-session-expired",
            t::cert_cloud_session_expired(),
            k,
        ));
    }
    if methods.len() > 1 {
        let labels: Vec<String> = methods
            .iter()
            .map(|method| method_label(*method).to_owned())
            .collect();
        let picker = Picker {
            key: "cert-cloud-auth",
            label: t::cert_cloud_auth_method(),
            values: labels,
            index: method_idx,
        };
        body = body.child(picker.build(st, k, layer, choose_auth));
    }
    match method {
        AuthMethod::Browser | AuthMethod::Client => {
            let client_id_label = t::cert_cloud_client_id();
            let input = TextInput::new(&cloud.client_id)
                .label(client_id_label)
                .dir(Direction::Ltr)
                .autocorrect(false)
                .spellcheck(false)
                .invalid(cloud.client_id_error.is_some())
                .width(None)
                .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.client_id)
                .on_change(|s: &mut App, _: &mut Tx| {
                    let st = &mut s.edit.sg.cert;
                    st.cloud.client_id_error = None;
                    st.cloud.footer_error = None;
                    st.error = None;
                })
                .on_submit(sign_in_action);
            body = body.child(
                Field::new()
                    .label(client_id_label)
                    .control(input.build(k).key("cert-cloud-client-id"))
                    .build(k)
                    .key("cert-cloud-client-id-row"),
            );
            if let Some(error) = &cloud.client_id_error {
                body = body.child(
                    crate::chrome::inline_error("cert-cloud-client-id-error", error.clone(), k)
                        .w_full(),
                );
            }
            let secret_label = if method == AuthMethod::Browser {
                t::cert_cloud_client_secret_optional()
            } else {
                t::cert_cloud_client_secret()
            };
            let secret = TextInput::new(&cloud.client_secret)
                .secure()
                .label(secret_label)
                .invalid(cloud.client_secret_error.is_some())
                .width(None)
                .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.client_secret)
                .on_change(|s: &mut App, _: &mut Tx| {
                    let st = &mut s.edit.sg.cert;
                    st.cloud.client_secret_error = None;
                    st.cloud.footer_error = None;
                    st.error = None;
                })
                .on_submit(sign_in_action);
            body = body.child(
                Field::new()
                    .label(secret_label)
                    .control(secret.build(k).key("cert-cloud-client-secret"))
                    .build(k)
                    .key("cert-cloud-client-secret-row"),
            );
            if let Some(error) = &cloud.client_secret_error {
                body = body.child(
                    crate::chrome::inline_error("cert-cloud-client-secret-error", error.clone(), k)
                        .w_full(),
                );
            }
        }
        AuthMethod::Token => {
            let label = t::cert_cloud_token();
            let token = TextInput::new(&cloud.token_input)
                .secure()
                .label(label)
                .dir(Direction::Ltr)
                .autocorrect(false)
                .spellcheck(false)
                .invalid(cloud.token_error.is_some())
                .width(None)
                .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.token_input)
                .on_change(|s: &mut App, _: &mut Tx| {
                    let st = &mut s.edit.sg.cert;
                    st.cloud.token_error = None;
                    st.cloud.footer_error = None;
                    st.error = None;
                })
                .on_submit(sign_in_action);
            body = body.child(
                Field::new()
                    .label(label)
                    .control(token.build(k).key("cert-cloud-token"))
                    .build(k)
                    .key("cert-cloud-token-row"),
            );
            if let Some(error) = &cloud.token_error {
                body = body.child(
                    crate::chrome::inline_error("cert-cloud-token-error", error.clone(), k)
                        .w_full(),
                );
            }
        }
    }
    // Checkbox box width plus its gap, so the hint starts under the checkbox label.
    let keep_offset = k.metrics.checkbox.map_or(16.0, |colors| colors.size)
        + k.metrics.checkbox_metrics.map_or(12.0, |metrics| metrics.gap);
    body = body.child(
        col()
            .key("cert-cloud-keep-signed-in-row")
            .w_full()
            .gap(4.0)
            .child(
                Checkbox::new(cloud.keep_signed_in)
                    .label(t::cert_cloud_keep_signed_in())
                    .description(t::cert_cloud_keep_signed_in_hint())
                    .hide_description()
                    .on_toggle(|s: &mut App| {
                        let cloud = &mut s.edit.sg.cert.cloud;
                        cloud.keep_signed_in = !cloud.keep_signed_in;
                    })
                    .build(k)
                    .key("cert-cloud-keep-signed-in"),
            )
            .child(hint(t::cert_cloud_keep_signed_in_hint(), k).pl(keep_offset)),
    );
    col()
        .w_full()
        .gap(12.0)
        .child(account_row(cloud, k))
        .child(body)
}

fn empty_cloud(cloud: &State, k: &Kit) -> El {
    let busy = cloud.busy == Some(BusyOp::Refresh);
    let icon = if busy {
        rune_kit::Spinner::new()
            .size(12.0)
            .color(crate::chrome::progress(k, k.c.text_muted))
            .build(k)
    } else {
        rune::icon(&ic::ARROW_UP_RIGHT, 12.0).color(k.c.icon_faint)
    };
    let action = Button::new(t::cert_check_again())
        .variant(ButtonVariant::Outline)
        .trailing(icon)
        .on_press(refresh_action)
        .build(k)
        .key("cert-cloud-refresh");
    col()
        .key("cert-empty-store")
        .w_full()
        .gap(4.0)
        .child(
            text(t::cert_cloud_empty())
                .font(k.ty.ui_medium)
                .color(k.c.text_strong)
                .wrap()
                .w_full(),
        )
        .child(row().mt(4.0).child(action))
}

fn details_body(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.sg.cert;
    let cloud = &st.cloud;
    let mut body = col()
        .key("cert-cloud-details")
        .w_full()
        .gap(12.0)
        .child(account_row(cloud, k));
    if cloud.session_notice == Some(SessionNotice::KeychainUnavailable) {
        body = body.child(session_notice(
            "cert-cloud-keychain-unavailable",
            t::cert_cloud_keychain_unavailable(),
            k,
        ));
    }
    if cloud.choices.is_empty() {
        return body.child(empty_cloud(cloud, k));
    }
    let index = cloud.selected.min(cloud.choices.len() - 1);
    let choice = &cloud.choices[index];
    let picker = Picker {
        key: "cert-cloud-cred",
        label: t::cert_pick(),
        values: cloud
            .choices
            .iter()
            .map(|choice| choice.name.clone())
            .collect(),
        index,
    };
    let mut identity = super::card(k)
        .key("cert-holder")
        .gap(8.0)
        .child(picker.build(st, k, layer, choose_credential));
    if let Some(error) = &cloud.cred_error {
        identity = identity
            .child(crate::chrome::inline_error("cert-cloud-cred-error", error.clone(), k).w_full());
    }
    let mut meta = row().w_full().center_y().gap(8.0).child(
        hint(choice.details.clone(), k)
            .help(choice.fingerprint.clone())
            .grow(1.0)
            .min_w(0.0),
    );
    if choice
        .cred
        .signature_qualifier
        .as_deref()
        .is_some_and(is_qc_qualifier)
    {
        meta = meta.child(
            text(t::cert_cloud_unverified())
                .font(k.ty.small_medium)
                .color(k.c.text_muted)
                .px(6.0)
                .py(3.0)
                .radius(5.0)
                .fill(k.c.layer_02)
                .help(t::cert_cloud_qc_claim()),
        );
    }
    body = body.child(identity.child(meta));
    signing_fields(s, k, layer, body).child(privacy(k))
}

fn approve_body(s: &App, k: &Kit) -> El {
    let st = &s.edit.sg.cert;
    let cloud = &st.cloud;
    let mut body = super::card(k).key("cert-cloud-approve");
    if let Some(path) = &cloud.pending_save_path {
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        body = body.child(
            text(t::cert_cloud_approve_about(filename.clone()))
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .truncate_middle()
                .help(filename)
                .w_full(),
        );
    }
    let Some(choice) = selected_choice(cloud) else {
        return body;
    };
    let cred = &choice.cred;
    match cred.auth.mode {
        AuthMode::OAuth2Code => {
            body = body.child(hint(t::cert_cloud_approve_browser(), k));
        }
        AuthMode::Explicit => {
            let mut any = false;
            if cred.needs_pin() {
                any = true;
                let label = clean_label(
                    cred.pin_object().and_then(|object| object.label.as_deref()),
                    t::cert_pin(),
                );
                let input = TextInput::new(&cloud.pin)
                    .secure()
                    .invalid(cloud.pin_error.is_some())
                    .label(label.clone())
                    .width(None)
                    .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.pin)
                    .on_change(|s: &mut App, _: &mut Tx| {
                        let st = &mut s.edit.sg.cert;
                        st.cloud.pin_error = None;
                        st.cloud.footer_error = None;
                        st.error = None;
                    })
                    .on_submit(sign_action);
                body = body.child(
                    Field::new()
                        .label(label)
                        .control(input.build(k).key("cert-cloud-pin"))
                        .build(k)
                        .key("cert-cloud-pin-row"),
                );
                if let Some(error) = &cloud.pin_error {
                    body = body.child(
                        crate::chrome::inline_error("cert-cloud-pin-error", error.clone(), k)
                            .w_full(),
                    );
                }
            }
            if cred.needs_otp() {
                any = true;
                let label = clean_label(
                    cred.otp_object().and_then(|object| object.label.as_deref()),
                    t::cert_cloud_otp(),
                );
                let input = TextInput::new(&cloud.otp)
                    .label(label.clone())
                    .width(None)
                    .dir(Direction::Ltr)
                    .autocorrect(false)
                    .spellcheck(false)
                    .invalid(cloud.otp_error.is_some())
                    .on_edit(|s: &mut App| &mut s.edit.sg.cert.cloud.otp)
                    .on_change(|s: &mut App, _: &mut Tx| {
                        let st = &mut s.edit.sg.cert;
                        st.cloud.otp_error = None;
                        st.cloud.footer_error = None;
                        st.error = None;
                    })
                    .on_submit(sign_action);
                let mut controls = row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(input.build(k).key("cert-cloud-otp").grow(1.0).min_w(0.0));
                if cloud.info.as_ref().is_some_and(can_send_otp) {
                    let sending = cloud.busy == Some(BusyOp::SendOtp) && st.job.is_some();
                    let send_label = if cloud.otp_sent {
                        t::cert_cloud_resend_code()
                    } else {
                        t::cert_cloud_send_code()
                    };
                    let send =
                        crate::chrome::busy_button(send_label, sending, ButtonVariant::Outline, k)
                            .control_size(ControlSize::Large)
                            .on_press(send_otp_action)
                            .build(k)
                            .key("cert-cloud-send-otp");
                    controls = controls.child(send);
                }
                body = body.child(
                    Field::new()
                        .label(label)
                        .control(controls)
                        .build(k)
                        .key("cert-cloud-otp-row"),
                );
                if let Some(error) = &cloud.otp_error {
                    body = body.child(
                        crate::chrome::inline_error("cert-cloud-otp-error", error.clone(), k)
                            .w_full(),
                    );
                }
                if cloud.otp_sent && cloud.otp_error.is_none() {
                    body = body.child(hint(t::cert_cloud_code_sent(), k));
                }
            }
            if !any {
                body = body.child(hint(t::cert_cloud_approve_provider(), k));
            }
        }
    }
    let mut outer = col()
        .w_full()
        .gap(12.0)
        .child(account_row(cloud, k));
    if cloud.session_notice == Some(SessionNotice::KeychainUnavailable) {
        outer = outer.child(session_notice(
            "cert-cloud-keychain-unavailable",
            t::cert_cloud_keychain_unavailable(),
            k,
        ));
    }
    outer.child(body)
}

fn normal_footer(st: &CertState, k: &Kit, busy: bool) -> El {
    let cloud = &st.cloud;
    let mut actions = row().w_full().gap(8.0).center_y();
    let back: Option<fn(&mut App)> = match cloud.step {
        Step::Connect => None,
        Step::SignIn => Some(reset_to_connect),
        Step::Details => Some(sign_in_again_action),
        Step::Approve => Some(back_details),
    };
    if !busy && let Some(back) = back {
        actions = actions.child(
            Button::new(t::back())
                .variant(ButtonVariant::Ghost)
                .on_press(back)
                .build(k)
                .key("cert-back"),
        );
    }
    actions = actions.child(el().grow(1.0));
    actions = actions.child(
        Button::new(t::cancel())
            .variant(ButtonVariant::Ghost)
            .on_press(|s: &mut App| super::close(s))
            .build(k)
            .key("cert-cancel"),
    );
    let unauthorized = cloud
        .footer_error
        .as_ref()
        .and_then(|error| error.error.as_ref())
        .is_some_and(|error| error.kind == CscErrorKind::Unauthorized)
        && matches!(cloud.step, Step::Details | Step::Approve);
    match cloud.step {
        Step::Connect => {
            actions = actions.child(
                crate::chrome::busy_button(t::cert_cloud_connect(), busy, ButtonVariant::Submit, k)
                    .on_press(connect_action)
                    .build(k)
                    .key("cert-ok"),
            );
        }
        Step::SignIn => {
            let label = if current_method(cloud) == AuthMethod::Browser {
                t::cert_cloud_sign_in_browser()
            } else {
                t::cert_cloud_sign_in()
            };
            actions = actions.child(
                crate::chrome::busy_button(label, busy, ButtonVariant::Submit, k)
                    .on_press(sign_in_action)
                    .build(k)
                    .key("cert-ok"),
            );
        }
        Step::Details => {
            if unauthorized {
                actions = actions.child(
                    Button::new(t::cert_cloud_sign_in_again())
                        .variant(ButtonVariant::Submit)
                        .on_press(sign_in_again_action)
                        .build(k)
                        .key("cert-cloud-sign-in-again"),
                );
            } else if !cloud.choices.is_empty() {
                let label = if st.needs_position() {
                    t::cert_cloud_place()
                } else {
                    t::cert_save()
                };
                actions = actions.child(
                    crate::chrome::busy_button(label, busy, ButtonVariant::Submit, k)
                        .on_press(details_action)
                        .build(k)
                        .key("cert-ok"),
                );
            }
        }
        Step::Approve => {
            if unauthorized {
                actions = actions.child(
                    Button::new(t::cert_cloud_sign_in_again())
                        .variant(ButtonVariant::Submit)
                        .on_press(sign_in_again_action)
                        .build(k)
                        .key("cert-cloud-sign-in-again"),
                );
            } else {
                actions = actions.child(
                    crate::chrome::busy_button(
                        t::cert_cloud_sign(),
                        busy,
                        ButtonVariant::Submit,
                        k,
                    )
                    .on_press(sign_action)
                    .build(k)
                    .key("cert-ok"),
                );
            }
        }
    }
    let Some(error) = &cloud.footer_error else {
        return actions;
    };
    let mut inner = col()
        .w_full()
        .gap(8.0)
        .child(crate::chrome::inline_error("cert-cloud-error", error.message.clone(), k).w_full());
    if let Some(csc) = &error.error {
        let details = details_text(csc);
        if !details.is_empty() {
            let toggle = Button::new(t::cert_cloud_details())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(toggle_error_details)
                .build(k)
                .key("cert-cloud-details-toggle");
            inner = inner.child(row().w_full().child(toggle));
            if error.details_open {
                inner = inner.child(
                    text(details)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .dir(Direction::Ltr)
                        .wrap_anywhere()
                        .w_full(),
                );
            }
        }
    }
    col().w_full().gap(8.0).child(inner).child(actions)
}

fn waiting_footer(st: &CertState, k: &Kit, kind: WaitKind) -> El {
    let cloud = &st.cloud;
    let words = match kind {
        WaitKind::Browser => t::cert_cloud_wait_browser(),
        WaitKind::Device => t::cert_cloud_wait_device(),
        WaitKind::Signing => t::cert_cloud_wait_signing(),
    };
    let status = row()
        .key("cert-cloud-wait")
        .role("status")
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .child(
            rune_kit::Spinner::new()
                .size(12.0)
                .color(crate::chrome::progress(k, k.c.text_muted))
                .build(k),
        )
        .child(
            text(words)
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .shrink()
                .min_w(0.0),
        );
    let mut footer = row().w_full().gap(8.0).center_y().child(status);
    if cloud.pending_url.is_some() {
        let label = if cloud.copied {
            t::cert_cloud_link_copied()
        } else {
            t::cert_cloud_copy_link()
        };
        let copy = Button::new(label)
            .variant(ButtonVariant::Outline)
            .on_press(|s: &mut App, tx: &mut Tx| {
                if let Some(url) = s.edit.sg.cert.cloud.pending_url.clone() {
                    tx.copy(url);
                    s.edit.sg.cert.cloud.copied = true;
                }
            })
            .build(k)
            .key("cert-cloud-copy");
        footer = footer.child(copy);
    }
    footer = footer.child(
        Button::new(t::cancel())
            .variant(ButtonVariant::Ghost)
            .on_press(cancel_wait_action)
            .build(k)
            .key("cert-cancel"),
    );
    footer
}

pub(super) fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.sg.cert;
    let Some(tab) = s.tab().filter(|tab| st.tab == Some(tab.id)) else {
        return;
    };
    let cloud = &st.cloud;
    let busy = st.job.is_some();
    let method = current_method(cloud);
    let wait_kind = if busy {
        match (cloud.busy, cloud.step) {
            (Some(BusyOp::SignIn), Step::SignIn) if method == AuthMethod::Browser => {
                Some(WaitKind::Browser)
            }
            (Some(BusyOp::Sign), Step::Approve) => {
                let choice = selected_choice(cloud);
                Some(
                    if choice.is_some_and(|c| matches!(c.cred.auth.mode, AuthMode::OAuth2Code)) {
                        WaitKind::Browser
                    } else if choice.is_some_and(|c| c.cred.needs_pin() || c.cred.needs_otp()) {
                        WaitKind::Signing
                    } else {
                        WaitKind::Device
                    },
                )
            }
            _ => None,
        }
    } else {
        None
    };
    let body = match cloud.step {
        Step::Connect => super::source(s, k, layer),
        Step::SignIn => sign_in_body(s, k, layer),
        Step::Details => details_body(s, k, layer),
        Step::Approve => approve_body(s, k),
    };
    let body = if cloud.step == Step::Connect {
        body
    } else {
        col()
            .w_full()
            .gap(12.0)
            .child(progress(cloud.step, k))
            .child(body)
    };
    let footer = if let Some(kind) = wait_kind {
        waiting_footer(st, k, kind)
    } else {
        normal_footer(st, k, busy)
    };
    super::frame(
        st,
        &tab.title,
        k,
        layer,
        body,
        footer,
        busy && cloud.signing(),
    );
}
