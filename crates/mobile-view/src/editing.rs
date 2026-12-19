//! A session edits the original engine file. Preview its overlay without serializing after every operation.
use super::*;
use reader_ops::edit::journal::{self, Extra, Identity, Journal};
use reader_ops::edit::{SaveOptions, open_engine, outline};

/// Reload recovery keeps unsaved work in browser storage. These caps keep one document's base
/// and journal bounded (the mobile view has one open document at a time); larger documents still
/// edit and save normally, just without a recovery copy.
const MAX_RECOVERY_BASE: usize = 32 << 20;
const MAX_RECOVERY_JOURNAL: usize = 4 << 20;

impl MobileView {
    pub(super) fn editor(&mut self) -> Result<&mut EditDoc, String> {
        if self.edit.is_none() {
            let pdf = self.base.as_ref().and_then(Document::engine_file).ok_or("This document cannot be edited")?;
            let edit = open_engine(pdf, None, None).map_err(|e| e.to_string())?;
            self.page_keys = edit.page_keys();
            self.edit = Some(edit);
        }
        self.edit.as_mut().ok_or_else(|| "Open a document".into())
    }
    pub(super) fn preview_document(&mut self) -> Result<(), String> {
        let Some(base) = &self.base else { return Err("Open a document".into()) };
        let doc = match &self.edit {
            Some(ed) if ed.has_overlay() => ed.overlay().and_then(|o| base.with_overlay(o)).map_err(|e| e.to_string())?,
            _ => base.clone(),
        };
        self.refresh(doc);
        self.error = None;
        Ok(())
    }
    pub fn apply(&mut self, op: Op) -> Result<(), String> {
        let additive = matches!(op, Op::AddMarkup { .. } | Op::AddSignature { .. });
        self.editor()?.apply(op).map_err(|e| e.to_string())?;
        if !additive {
            self.feedback.clear();
        }
        if let Err(e) = self.preview_document() {
            if let Some(edit) = self.edit.as_mut() {
                let _ = edit.undo();
                edit.forget_redo();
            }
            let _ = self.preview_document();
            return Err(e);
        }
        Ok(())
    }
    fn history(&mut self, undo: bool) {
        let Some(ed) = self.edit.as_mut() else { return };
        let result = match undo {
            true if ed.can_undo() => ed.undo(),
            false if ed.can_redo() => ed.redo(),
            _ => return,
        };
        self.feedback.clear();
        if let Err(e) = result.map_err(|e| e.to_string()).and_then(|_| self.preview_document()) {
            self.report(e);
        }
    }
    pub fn undo(&mut self) {
        self.history(true);
    }
    pub fn redo(&mut self) {
        self.history(false);
    }
    /// A snapshot only. The host acknowledges the revision after its write completes.
    pub fn save_bytes(&mut self) -> Result<Vec<u8>, String> {
        if self.field.is_some() {
            self.submit_field()?;
        }
        let bytes = self.editor()?.to_bytes(&SaveOptions::default()).map_err(|e| e.to_string())?;
        self.error = None;
        Ok(bytes)
    }
    pub(super) fn send_pdf(&mut self, request: fn(String, Vec<u8>) -> Request) {
        match self.save_bytes() {
            Ok(bytes) => {
                let name = if self.name.to_ascii_lowercase().ends_with(".pdf") { self.name.clone() } else { format!("{}.pdf", self.name) };
                self.request(request(name, bytes));
                self.show(None);
            }
            Err(e) => self.report(e),
        }
    }

    pub fn bookmark(&mut self, page: usize) -> Result<(), String> {
        if page >= self.layout.len() {
            return Err("Choose a page in this document".into());
        }
        let mut items = outline::read(self.editor()?);
        let title = reader_i18n::t::mobile_page(page + 1);
        if let Some(i) = items.iter().position(|item| item.target.page() == Some(page) && item.title == title && item.children.is_empty()) {
            items.remove(i);
        } else {
            items.push(outline::Entry {
                title,
                target: outline::Target::Page(outline::View { page, left: None, top: None, zoom: None }),
                ..Default::default()
            });
        }
        self.apply(Op::SetOutline { items })
    }

    /// Stable while previews of edits replace `doc`; changes when another document opens.
    pub fn document_key(&self) -> u64 {
        self.base.as_ref().map_or(0, Document::id)
    }

    /// Whether a host request writes a copy of this document (a save, not an export or a share).
    pub fn saving_request(&self, request: &Request) -> bool {
        match request {
            Request::Save(..) | Request::DriveSave(..) => true,
            Request::Download(name, _) => {
                let expected = if self.name.to_ascii_lowercase().ends_with(".pdf") { self.name.clone() } else { format!("{}.pdf", self.name) };
                *name == expected
            }
            _ => false,
        }
    }

    /// The edited document as saved bytes, for keeping a recent copy that still edits.
    pub(super) fn saved_document(&self) -> Option<Document> {
        let bytes = self.edit.as_ref()?.to_bytes(&SaveOptions::default()).ok()?;
        Document::from_bytes(bytes, None).ok()
    }

    fn recovery_allowed(edit: &EditDoc) -> bool {
        // A browser copy of the base would keep what a redaction removed until the save deletes it.
        journal::allowed(edit) && !edit.history().iter().any(|o| matches!(o, Op::Redact { .. }))
    }

    /// The original bytes to keep beside the journal, once per dirty session.
    pub fn recovery_base(&self) -> Option<Vec<u8>> {
        self.base.as_ref()?;
        if !self.dirty() {
            return None;
        }
        let edit = self.edit.as_ref()?;
        if !Self::recovery_allowed(edit) {
            return None;
        }
        let data = edit.source(0).data();
        (data.len() <= MAX_RECOVERY_BASE).then(|| data.to_vec())
    }

    /// The unsaved operations as a journal, encoded only when the host flushes after a quiet
    /// period, never the whole PDF on each edit.
    pub fn recovery_journal(&self) -> Option<Vec<u8>> {
        self.base.as_ref()?;
        if !self.dirty() {
            return None;
        }
        let edit = self.edit.as_ref()?;
        if !Self::recovery_allowed(edit) {
            return None;
        }
        let data = edit.source(0).data();
        if data.len() > MAX_RECOVERY_BASE {
            return None;
        }
        let file = Identity::from_bytes(std::path::Path::new(&self.name), data, 0);
        let bytes = Journal::of_edits(edit, file).encode();
        (bytes.len() <= MAX_RECOVERY_JOURNAL).then_some(bytes)
    }

    /// Reopen a document from its recovery base with its journaled edits, unsaved.
    pub fn recover(&mut self, name: &str, base: Vec<u8>, bytes: &[u8]) -> Result<(), String> {
        if base.len() > MAX_RECOVERY_BASE || bytes.len() > MAX_RECOVERY_JOURNAL {
            return Err("The recovered changes are too large.".into());
        }
        let journal = Journal::decode(bytes).map_err(|e| e.to_string())?;
        if journal.sealed() {
            return Err("The recovered changes need a password.".into());
        }
        let identity = Identity::from_bytes(std::path::Path::new(name), &base, 0);
        if !identity.same(&journal.file) {
            return Err("The recovered file doesn't match its saved copy.".into());
        }
        if journal.sources.iter().any(|s| !matches!(s, Extra::Bytes(_))) {
            return Err("The recovered changes use a file that isn't available.".into());
        }
        let doc = Document::from_bytes(base, None).map_err(|e| e.to_string())?;
        if doc.page_count() == 0 {
            return Err("This document has no pages".into());
        }
        self.open_document(name, doc)?;
        let result = self.replay_recovery(&journal);
        if let Err(e) = result {
            self.edit = None;
            self.saved = 0;
            let _ = self.preview_document();
            return Err(e);
        }
        self.saved = 0;
        Ok(())
    }

    fn replay_recovery(&mut self, journal: &Journal) -> Result<(), String> {
        {
            let edit = self.editor()?;
            for (i, source) in journal.sources.iter().enumerate() {
                let Extra::Bytes(data) = source else {
                    return Err("The recovered changes use a file that isn't available.".into());
                };
                let source = reader_ops::edit::source(Arc::new(reader_ops::Bytes::Owned(data.clone())), None, None, (i + 1) as u16)
                    .map_err(|e| e.to_string())?;
                edit.add_source(Arc::new(source));
            }
            let (_, failed) = journal.replay(edit);
            if let Some(e) = failed {
                return Err(format!("Couldn't restore all the changes. {e}"));
            }
        }
        self.preview_document()
    }
}
