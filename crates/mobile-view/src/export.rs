use super::*;
use reader_core::CancelToken;
use reader_i18n::t;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Text,
    Markdown,
    Word,
    Excel,
    Pdf,
    Reduce,
}

impl MobileView {
    pub(super) fn export(&mut self, format: Format) -> Result<(), String> {
        self.error = None;
        let result = self.export_inner(format);
        if let Err(e) = &result {
            self.error = Some(e.clone());
        }
        result
    }

    fn export_inner(&mut self, format: Format) -> Result<(), String> {
        let cancel = CancelToken::new();
        let stem = self.file_stem();

        if format == Format::Reduce {
            if !self.is_editable() {
                return Err(t::format_read_only_cant_edit().to_string());
            }
            let bytes = {
                let editor = self.editor()?;
                reader_ops::edit::compress::reduce_to_bytes(editor, Default::default(), &cancel).map_err(|e| e.to_string())?.0
            };
            self.request(Request::Download(format!("{stem}-reduced.pdf"), bytes));
            return Ok(());
        }
        if format == Format::Pdf {
            let doc = self.doc.clone().ok_or_else(|| "no document".to_owned())?;
            let bytes = reader_ops::convert::to_pdf(&doc, &reader_ops::convert::ConvertOptions::default(), &cancel)
                .map_err(|_| t::convert_to_pdf_failed().to_string())?;
            self.request(Request::Download(format!("{stem}.pdf"), bytes));
            return Ok(());
        }

        let doc = self.doc.clone().ok_or_else(|| "no document".to_owned())?;
        let (export_format, ext) = match format {
            Format::Text => (reader_export::Format::Text, "txt"),
            Format::Markdown => (reader_export::Format::Markdown, "md"),
            Format::Word => (reader_export::Format::Docx, "docx"),
            Format::Excel => (reader_export::Format::Xlsx, "xlsx"),
            Format::Pdf | Format::Reduce => unreachable!(),
        };
        let pages: Vec<usize> = (0..doc.page_count()).collect();
        let opts = reader_export::Options { format: export_format, ..Default::default() };
        let mut out = Vec::new();
        reader_export::export(&doc, &pages, &opts, None, &cancel, &mut out).map_err(|e| e.message)?;
        self.request(Request::Download(format!("{stem}.{ext}"), out));
        Ok(())
    }

    fn file_stem(&self) -> String {
        let name = self.name.rsplit(['/', '\\']).next().unwrap_or(&self.name);
        let stem = name.strip_suffix(".pdf").or_else(|| name.rsplit_once('.').map(|(s, _)| s)).unwrap_or(name);
        if stem.is_empty() { "document".to_owned() } else { stem.to_owned() }
    }
}
