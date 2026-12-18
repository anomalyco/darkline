use super::*;
use reader_export::replace::{self, Match};

impl MobileView {
    pub(super) fn replace_text(&mut self, value: &str) -> Result<(), String> {
        let (a, b) = self.selection.ok_or("Select the words to edit")?.range();
        if a == b {
            return Err("Select the words to edit".into());
        }
        if a.page != b.page {
            return Err("Select words on one page".into());
        }
        let rects: Vec<[f64; 4]> = self.selected_rects().into_iter().map(|(_, r)| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]).collect();
        if rects.is_empty() {
            return Err("Select the words to edit".into());
        }
        if value == self.selected_text() {
            self.selection = None;
            return Ok(());
        }
        let hit = Match { page: a.page, start: a.index, end: b.index, rects };
        let view = self.doc.clone().ok_or("Open a document")?;
        let result = replace::replace(self.editor()?, &view, &[hit], value, &reader_core::CancelToken::new()).map_err(|e| e.to_string())?;
        if let Some(r) = result.refused.first() {
            return Err(r.reason.clone());
        }
        self.preview_document()
    }
}
