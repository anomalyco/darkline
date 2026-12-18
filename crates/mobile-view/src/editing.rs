//! A session edits the original engine file. Preview its overlay without serializing after every operation.
use super::*;
use reader_ops::edit::{SaveOptions, open_engine, outline};

impl MobileView {
    pub(super) fn editor(&mut self) -> Result<&mut EditDoc, String> {
        if self.edit.is_none() {
            let pdf = self.base.as_ref().and_then(Document::engine_file).ok_or("This document cannot be edited")?;
            self.edit = Some(open_engine(pdf, None, None).map_err(|e| e.to_string())?);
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
        self.editor()?.apply(op).map_err(|e| e.to_string())?;
        self.preview_document()
    }
    fn history(&mut self, undo: bool) {
        let Some(ed) = self.edit.as_mut() else { return };
        let result = match undo {
            true if ed.can_undo() => ed.undo(),
            false if ed.can_redo() => ed.redo(),
            _ => return,
        };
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
        self.editor()?.to_bytes(&SaveOptions::default()).map_err(|e| e.to_string())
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
}
