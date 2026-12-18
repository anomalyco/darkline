//! Verification is scoped to one open PDF and one dialog. Never verify a fresh read of
//! its path: another process can replace the file while these pages are still on screen.
use crate::{app::App, edit};
use reader_core::Document;
use reader_ops::edit::{
    self as ops,
    certificate::{self, SignatureReport, Trust},
};
use rune::{FileDialogOptions, Tx};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
};
use zeroize::Zeroizing;

mod preview;
mod view;
pub(crate) use view::dialog;

#[derive(Default)]
pub(crate) struct Viewer {
    state: Option<State>,
    zoom: rune_kit::ImageZoom,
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
    Page(preview::Rendered),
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
            .is_some_and(|t| self.tab == t.id && self.revision == t.edit.rev() && t.doc.as_ref().is_some_and(|d| d.id() == self.doc.id()))
    }

    fn selected(&self) -> Option<&SignatureReport> {
        self.reports.get(self.selected?)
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

    fn check(&mut self, path: PathBuf, root: Option<PathBuf>) {
        let doc = self.doc.clone();
        self.work(move || {
            let trust = Trust::new(root.as_deref(), None).map_err(|_| Problem::Root)?;
            let pdf = snapshot(&doc, &path)?;
            let reports = certificate::verify(&pdf, &trust).map_err(|_| Problem::Read)?;
            Ok(Outcome::Reports(reports, root))
        });
    }
}

fn snapshot(doc: &Document, path: &std::path::Path) -> Result<ops::EditDoc, Problem> {
    let password = edit::document::password(path).map(Zeroizing::new);
    let pdf = doc.engine_file().ok_or(Problem::Read)?;
    ops::open_engine(pdf, password.as_ref().map(|pw| pw.as_str()), None).map_err(|_| Problem::Read)
}

pub(crate) fn active(s: &App) -> bool {
    s.signatures.state.as_ref().is_some_and(|st| st.current(s))
}

pub(crate) fn close(s: &mut App) {
    s.signatures.state = None;
}

pub(crate) fn open(s: &mut App) {
    begin(s, None);
}

pub(crate) fn open_field(s: &mut App, field: String) {
    begin(s, Some(field));
}

fn begin(s: &mut App, field: Option<String>) {
    if active(s) || !edit::commit_typing(s) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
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
        st.check(tab.path.clone(), None);
    }
    s.signatures.state = Some(st);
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
    match result {
        Ok(Outcome::Reports(reports, root)) => {
            // A malformed form may give several fields the same name. Let the
            // user choose in that case; never silently inspect the first one.
            if let Some(field) = st.field.take() {
                let mut matches = reports.iter().enumerate().filter(|(_, r)| r.field == field);
                if let Some((i, _)) = matches.next()
                    && matches.next().is_none()
                {
                    st.selected = Some(i);
                }
            }
            st.reports = reports;
            st.root = root;
        }
        Ok(Outcome::Page(rendered)) => {
            st.preview = Some(rendered.into());
            s.signatures.zoom.reset();
            tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
        }
        Err(problem) => st.problem = Some(problem),
    }
    true
}

fn choose_root(s: &mut App, tx: &mut Tx) {
    let Some(st) = &s.signatures.state else { return };
    let session = Arc::downgrade(&st.session);
    let options = FileDialogOptions { title: reader_i18n::t::signature_root().into(), ..Default::default() }.filter("PEM", &["pem", "crt"]);
    crate::files::ask_open(tx, options, move |s, paths, _| {
        if let Some(path) = paths.into_iter().next()
            && session.upgrade().is_some()
        {
            check_with(s, Some(path));
        }
    });
}

fn check_with(s: &mut App, root: Option<PathBuf>) {
    if !active(s) {
        return;
    }
    let Some(path) = s.tab().map(|t| t.path.clone()) else { return };
    if let Some(st) = &mut s.signatures.state {
        st.check(path, root);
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
