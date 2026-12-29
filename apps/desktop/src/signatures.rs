//! Verification is scoped to one open PDF and one panel. Never verify a fresh read of
//! its path: another process can replace the file while these pages are still on screen.
use crate::{app::App, config, edit};
use reader_core::Document;
use reader_i18n::t;
use reader_ops::edit::certificate::csc::{CscClient, CscConfig, CscError, CscErrorKind, ProviderPreset, ServiceInfo};
use reader_ops::edit::{
    self as ops,
    certificate::{self, eutl::{self, EutlMeta, EutlStore, RefreshReport}, SignatureReport, Trust},
};
use rune::{FileDialogOptions, Tx};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
};
use zeroize::Zeroizing;

pub(crate) mod keychain;
mod preview;
mod view;
pub(crate) use view::{dialog, panel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EutlError {
    Failed,
    FailedCached,
}

#[derive(Clone, Debug)]
pub(crate) struct EutlStatus {
    pub enabled: bool,
    pub busy: bool,
    pub meta: Option<EutlMeta>,
    pub error: Option<EutlError>,
}

#[derive(Default)]
struct EutlState {
    meta: Option<EutlMeta>,
    meta_loaded: bool,
    job: Option<Receiver<Result<RefreshReport, String>>>,
    cancel: Option<Arc<AtomicBool>>,
    error: Option<EutlError>,
}

#[derive(Default)]
pub(crate) struct Viewer {
    state: Option<State>,
    zoom: rune_kit::ImageZoom,
    eutl: EutlState,
}

struct State {
    tab: u64,
    revision: u64,
    doc: Document,
    session: Arc<()>,
    field: Option<String>,
    reports: Vec<SignatureReport>,
    root: Option<PathBuf>,
    selected: Option<usize>,
    certificate: bool,
    copied: Option<&'static str>,
    preview: Option<preview::Page>,
    problem: Option<Problem>,
    job: Option<Receiver<Result<Outcome, Problem>>>,
}

enum Outcome {
    Reports(Vec<SignatureReport>, Option<PathBuf>),
    Page(preview::Page),
}

#[derive(Clone, Copy)]
enum Problem {
    Changed,
    Read,
    Root,
    Preview,
}

fn revision(tab: &crate::tab::Tab) -> Option<&Document> {
    match tab.edit.editor.as_ref().and_then(edit::Editor::saved_pdf) {
        Some(Ok(doc)) => Some(doc),
        _ => tab.doc.as_ref(),
    }
}

impl State {
    fn current(&self, s: &App) -> bool {
        s.tab().is_some_and(|t| self.tab == t.id && self.revision == t.edit.rev() && revision(t).is_some_and(|d| d.id() == self.doc.id()))
    }

    fn selected(&self) -> Option<&SignatureReport> {
        self.reports.get(self.selected?)
    }

    // Multiple fields can share a name. In that case let the user choose.
    fn select_field(&mut self, field: &str) {
        let mut matches = self.reports.iter().enumerate().filter_map(|(i, r)| (r.field == field).then_some(i));
        self.selected = matches.next().filter(|_| matches.next().is_none());
    }

    fn work(&mut self, job: impl FnOnce() -> Result<Outcome, Problem> + Send + 'static) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.problem = None;
        self.job = Some(rx);
        if crate::background::spawn("verify-signatures", move || {
            let _ = tx.send(job());
            crate::boot::wake();
        })
        .is_err()
        {
            self.job = None;
            self.problem = Some(Problem::Read);
        }
    }

    fn check(&mut self, path: PathBuf, root: Option<PathBuf>, cache: Option<PathBuf>) {
        let doc = self.doc.clone();
        self.work(move || {
            let store = if eutl_enabled() {
                cache.as_deref().filter(|file| file.exists()).and_then(|file| eutl::cached_open(file).ok())
            } else {
                None
            };
            let trust = Trust::new(root.as_deref(), None).map_err(|_| Problem::Root)?.with_eutl(store);
            let pdf = snapshot(&doc, &path)?;
            let reports = certificate::verify(&pdf, &trust).map_err(|_| Problem::Read)?;
            Ok(Outcome::Reports(reports, root))
        });
    }
}

fn snapshot(doc: &Document, path: &std::path::Path) -> Result<ops::EditDoc, Problem> {
    if !doc.capabilities().contains(reader_core::FormatCapabilities::SIGNATURES) {
        return Err(Problem::Read);
    }
    let password = edit::document::password(path).map(Zeroizing::new);
    let pdf = doc.engine_file().ok_or(Problem::Read)?;
    ops::open_engine(pdf, password.as_ref().map(|pw| pw.as_str()), None).map_err(|_| Problem::Read)
}

pub(crate) fn shown(s: &App) -> bool {
    s.signatures.state.as_ref().is_some_and(|st| st.current(s))
}

// Only the comparison owns the keyboard. Keep the document usable beside the panel.
pub(crate) fn active(s: &App) -> bool {
    s.signatures.state.as_ref().is_some_and(|st| st.preview.is_some() && st.current(s))
}

pub(crate) fn close(s: &mut App) {
    s.signatures.state = None;
}

pub(crate) fn open(s: &mut App) {
    if shown(s) {
        close(s);
    } else {
        begin(s, None);
    }
}

pub(crate) fn open_field(s: &mut App, field: String) {
    if shown(s)
        && let Some(st) = &mut s.signatures.state
    {
        if st.reports.is_empty() {
            st.field = Some(field);
        } else {
            st.job = None;
            st.problem = None;
            st.certificate = false;
            st.copied = None;
            st.select_field(&field);
        }
    } else {
        begin(s, Some(field));
    }
}

fn begin(s: &mut App, field: Option<String>) {
    if !edit::commit_typing(s) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = revision(tab).cloned() else { return };
    if !doc.capabilities().contains(reader_core::FormatCapabilities::SIGNATURES) {
        return;
    }
    let cache = eutl_cache_path(s);
    let mut st = State {
        tab: tab.id,
        revision: tab.edit.rev(),
        doc,
        session: Arc::new(()),
        field,
        reports: Vec::new(),
        root: None,
        selected: None,
        certificate: false,
        copied: None,
        preview: None,
        problem: None,
        job: None,
    };
    if tab.edit.dirty() {
        st.problem = Some(Problem::Changed);
    } else {
        st.check(tab.path.clone(), None, cache);
    }
    if edit::notes::shown(s) {
        edit::notes::toggle(s);
    }
    s.signatures.state = Some(st);
}

pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let eutl_changed = poll_eutl(s);
    let Some(st) = s.signatures.state.as_ref() else { return eutl_changed };
    if !st.current(s) || edit::notes::shown(s) {
        close(s);
        return true;
    }
    let moving = st.preview.is_some() && s.signatures.zoom.poll(tx.clock(), tx);
    let Some(rx) = &st.job else { return eutl_changed || moving };
    let result = match rx.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return eutl_changed || moving,
        Err(mpsc::TryRecvError::Disconnected) => Err(Problem::Read),
    };
    let Some(st) = &mut s.signatures.state else { return eutl_changed };
    st.job = None;
    match result {
        Ok(Outcome::Reports(reports, root)) => {
            st.reports = reports;
            if let Some(field) = st.field.take() {
                st.select_field(&field);
            }
            st.root = root;
        }
        Ok(Outcome::Page(rendered)) => {
            st.preview = Some(rendered);
            s.signatures.zoom.reset();
            tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
        }
        Err(problem) => st.problem = Some(problem),
    }
    true
}

fn eutl_dir(s: &App) -> Option<PathBuf> {
    s.dirs.as_ref().map(|d| d.cache().join("eutl"))
}

fn eutl_cache_path(s: &App) -> Option<PathBuf> {
    eutl_dir(s).map(|dir| dir.join(eutl::CACHE_FILE))
}

pub(crate) fn eutl_enabled() -> bool {
    config::switch("signatures.eutl").unwrap_or(false)
}

pub(crate) fn allow_non_document_certs() -> bool {
    config::switch("signatures.allow-non-document-certs").unwrap_or(false)
}

pub(crate) fn set_allow_non_document_certs(on: bool) {
    config::set("signatures.allow-non-document-certs", on.then_some(toml_edit::Value::from(true)));
}

pub(crate) fn eutl_status(s: &App) -> EutlStatus {
    let enabled = eutl_enabled();
    let busy = s.signatures.eutl.job.is_some();
    let mut meta = s.signatures.eutl.meta.clone();
    if !s.signatures.eutl.meta_loaded && (enabled || busy) {
        meta = eutl_cache_path(s).filter(|file| file.exists()).and_then(|file| EutlStore::read_meta(&file).ok());
    }
    EutlStatus { enabled, busy, meta, error: s.signatures.eutl.error }
}

fn stop_eutl_job(eutl: &mut EutlState) {
    if let Some(cancel) = eutl.cancel.take() {
        cancel.store(true, Ordering::Relaxed);
    }
    eutl.job = None;
}

fn eutl_failure(s: &mut App) {
    if let Some(meta) = eutl_cache_path(s).and_then(|file| EutlStore::read_meta(&file).ok()) {
        s.signatures.eutl.meta = Some(meta);
        s.signatures.eutl.meta_loaded = true;
        s.signatures.eutl.error = Some(EutlError::FailedCached);
    } else {
        config::set("signatures.eutl", None::<toml_edit::Value>);
        eutl::clear_cache();
        s.signatures.eutl.meta = None;
        s.signatures.eutl.meta_loaded = false;
        s.signatures.eutl.error = Some(EutlError::Failed);
        reverify(s);
    }
}

pub(crate) fn set_eutl_enabled(s: &mut App, on: bool) {
    config::set("signatures.eutl", on.then_some(toml_edit::Value::from(true)));
    if on {
        s.signatures.eutl.error = None;
        if let Some(meta) = eutl_cache_path(s).and_then(|file| EutlStore::read_meta(&file).ok()) {
            s.signatures.eutl.meta = Some(meta);
            s.signatures.eutl.meta_loaded = true;
            reverify(s);
        } else {
            s.signatures.eutl.meta = None;
            s.signatures.eutl.meta_loaded = false;
            refresh_eutl(s);
        }
    } else {
        stop_eutl_job(&mut s.signatures.eutl);
        s.signatures.eutl.error = None;
        eutl::clear_cache();
        reverify(s);
    }
}

pub(crate) fn refresh_eutl(s: &mut App) {
    if s.signatures.eutl.job.is_some() {
        return;
    }
    let Some(dir) = eutl_dir(s) else { return };
    let cancel = Arc::new(AtomicBool::new(false));
    let opts = eutl::RefreshOptions { cancel: cancel.clone(), ..Default::default() };
    let (tx, rx) = mpsc::channel();
    s.signatures.eutl.error = None;
    s.signatures.eutl.cancel = Some(cancel);
    s.signatures.eutl.job = Some(rx);
    if crate::background::spawn("eutl-refresh", move || {
        let _ = tx.send(eutl::refresh(&dir, &opts));
        crate::boot::wake();
    })
    .is_err()
    {
        s.signatures.eutl.job = None;
        s.signatures.eutl.cancel = None;
        eutl_failure(s);
    }
}

pub(crate) fn cancel_eutl(s: &mut App) {
    stop_eutl_job(&mut s.signatures.eutl);
    s.signatures.eutl.error = None;
    if let Some(meta) = eutl_cache_path(s).and_then(|file| EutlStore::read_meta(&file).ok()) {
        s.signatures.eutl.meta = Some(meta);
        s.signatures.eutl.meta_loaded = true;
    } else {
        config::set("signatures.eutl", None::<toml_edit::Value>);
        eutl::clear_cache();
        s.signatures.eutl.meta = None;
        s.signatures.eutl.meta_loaded = false;
        reverify(s);
    }
}

fn poll_eutl(s: &mut App) -> bool {
    let result = {
        let Some(rx) = &s.signatures.eutl.job else { return false };
        match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(String::new()),
        }
    };
    s.signatures.eutl.job = None;
    s.signatures.eutl.cancel = None;
    match result {
        Ok(report) => {
            let failed_cached =
                !report.failed.is_empty() && report.meta.missing_territories.is_empty();
            s.signatures.eutl.meta = Some(report.meta);
            s.signatures.eutl.meta_loaded = true;
            s.signatures.eutl.error = failed_cached.then_some(EutlError::FailedCached);
            eutl::clear_cache();
            reverify(s);
        }
        Err(message) => {
            if message != "cancelled" {
                eutl_failure(s);
            }
        }
    }
    true
}

fn reverify(s: &mut App) {
    if !shown(s) {
        return;
    }
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let cache = eutl_cache_path(s);
    if let Some(st) = &mut s.signatures.state {
        if matches!(st.problem, Some(Problem::Changed)) {
            return;
        }
        st.job = None;
        let root = st.root.clone();
        st.check(path, root, cache);
    }
}

pub(crate) fn eutl_date_text(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    let iso = format!("{year:04}-{month:02}-{day:02}");
    crate::edit::document::day_text(&iso)
}

pub(crate) fn trim_cache() {
    eutl::clear_cache();
}

pub(crate) fn preset_name(preset: &ProviderPreset) -> String {
    if preset.id == "local-bridge" { t::cert_cloud_local_bridge().into() } else { preset.name.into() }
}

// Use exactly the same CA limits and HTTPS discovery in Settings and when signing.
pub(crate) fn discover_provider(raw: String, ca: Option<PathBuf>) -> Result<(CscClient, CscConfig, ServiceInfo), CscError> {
    let mut config = CscConfig::new(raw);
    if let Some(path) = ca {
        const MAX_CA_BYTES: u64 = 256 * 1024;
        let file = std::fs::File::open(&path).map_err(|_| CscError::new(CscErrorKind::Protocol, ""))?;
        let mut bytes = Vec::new();
        file.take(MAX_CA_BYTES + 1).read_to_end(&mut bytes).map_err(|_| CscError::new(CscErrorKind::Protocol, ""))?;
        if bytes.len() as u64 > MAX_CA_BYTES {
            return Err(CscError::new(CscErrorKind::ResponseTooLarge, ""));
        }
        config = config.with_ca_pem_or_der(&bytes)?;
    }
    let client = CscClient::new(config.clone())?;
    let info = client.info()?;
    Ok((client, config, info))
}

pub(crate) fn provider_name(name: &str) -> String {
    name.chars().filter(|&c| !c.is_control() && !matches!(c as u32, 0x61c | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfeff))
        .collect::<String>().trim().chars().take(64).collect()
}

const PROVIDERS_FILE: &str = "csc-providers.json";
const MAX_PROVIDERS: usize = 32;
const MAX_PROVIDERS_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedProvider {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_path: Option<String>,
}

fn providers_path(dirs: Option<&rune::dirs::AppDirs>) -> Option<PathBuf> {
    dirs.map(|d| d.config().join(PROVIDERS_FILE))
}

fn provider_key(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn trimmed(value: &str, max: usize) -> String {
    value.trim().chars().take(max).collect()
}

fn sanitize_provider(provider: SavedProvider) -> SavedProvider {
    SavedProvider {
        name: trimmed(&provider.name, 256),
        url: trimmed(&provider.url, 2048),
        client_id: provider.client_id.map(|v| trimmed(&v, 1024)).filter(|v| !v.is_empty()),
        ca_path: provider.ca_path.map(|v| trimmed(&v, 4096)).filter(|v| !v.is_empty()),
    }
}

fn save_providers(path: &Path, mut list: Vec<SavedProvider>) -> bool {
    let mut bytes = match serde_json::to_vec(&list) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    while bytes.len() as u64 > MAX_PROVIDERS_BYTES && !list.is_empty() {
        list.pop();
        bytes = match serde_json::to_vec(&list) {
            Ok(bytes) => bytes,
            Err(_) => return false,
        };
    }
    if let Some(parent) = path.parent()
        && let Err(e) = reader_core::private::dir(parent)
    {
        tracing::warn!("can't prepare {}: {e}", path.display());
        return false;
    }
    if let Err(e) = reader_core::private::write(path, &bytes) {
        tracing::warn!("can't save {}: {e}", path.display());
        return false;
    }
    true
}

pub(crate) fn saved_providers(dirs: Option<&rune::dirs::AppDirs>) -> Vec<SavedProvider> {
    let Some(path) = providers_path(dirs) else { return Vec::new() };
    let Ok(file) = std::fs::File::open(&path) else { return Vec::new() };
    let mut bytes = Vec::new();
    if file.take(MAX_PROVIDERS_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_PROVIDERS_BYTES {
        return Vec::new();
    }
    let Ok(list) = serde_json::from_slice::<Vec<SavedProvider>>(&bytes) else { return Vec::new() };
    let mut seen = HashSet::new();
    list.into_iter()
        .map(sanitize_provider)
        .filter(|provider| {
            let key = provider_key(&provider.url);
            !key.is_empty() && seen.insert(key)
        })
        .take(MAX_PROVIDERS)
        .collect()
}

pub(crate) fn remember_provider(dirs: Option<&rune::dirs::AppDirs>, provider: SavedProvider) -> bool {
    let Some(path) = providers_path(dirs) else { return false };
    let sanitized = sanitize_provider(provider.clone());
    if sanitized.url != provider.url || sanitized.client_id != provider.client_id || sanitized.ca_path != provider.ca_path {
        return false;
    }
    let provider = sanitized;
    let key = provider_key(&provider.url);
    if key.is_empty() {
        return false;
    }
    let mut list = saved_providers(dirs);
    list.retain(|p| provider_key(&p.url) != key);
    list.insert(0, provider);
    list.truncate(MAX_PROVIDERS);
    save_providers(&path, list)
}

pub(crate) fn remember_provider_from_settings(
    dirs: Option<&rune::dirs::AppDirs>,
    provider: SavedProvider,
) -> bool {
    let key = provider_key(&provider.url);
    let existing = saved_providers(dirs)
        .into_iter()
        .find(|saved| provider_key(&saved.url) == key);
    let identity_changed = existing.as_ref().is_some_and(|existing| {
        existing.client_id != provider.client_id || existing.ca_path != provider.ca_path
    });
    let saved = remember_provider(dirs, provider.clone());
    if saved && identity_changed {
        keychain::delete_session_async(&provider.url);
    }
    saved
}

pub(crate) fn remove_provider(dirs: Option<&rune::dirs::AppDirs>, url: &str) {
    let key = provider_key(url);
    if key.is_empty() {
        return;
    }
    keychain::delete_session_async(url);
    let Some(path) = providers_path(dirs) else { return };
    let mut list = saved_providers(dirs);
    let before = list.len();
    list.retain(|provider| provider_key(&provider.url) != key);
    if list.len() != before {
        save_providers(&path, list);
    }
}

fn choose_root(s: &mut App, tx: &mut Tx) {
    let Some(st) = &s.signatures.state else { return };
    let session = Arc::downgrade(&st.session);
    let options = FileDialogOptions { title: reader_i18n::t::signature_root().into(), ..Default::default() }
        .filter("PEM, DER", &["pem", "crt", "cer", "der"]);
    crate::files::ask_open(tx, options, move |s, paths, _| {
        if let Some(path) = paths.into_iter().next()
            && session.upgrade().is_some()
        {
            check_with(s, Some(path));
        }
    });
}

fn check_with(s: &mut App, root: Option<PathBuf>) {
    if !shown(s) {
        return;
    }
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    let cache = eutl_cache_path(s);
    if let Some(st) = &mut s.signatures.state {
        st.check(path, root, cache);
    }
}

fn back(s: &mut App) {
    let Some(st) = &mut s.signatures.state else { return };
    st.problem = None;
    st.copied = None;
    // A render requested on the previous screen must not reopen it.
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
