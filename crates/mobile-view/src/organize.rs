use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Rotate,
    Delete,
    Duplicate,
    Earlier,
    Later,
    Insert,
}

impl MobileView {
    pub(super) fn organize(&mut self, action: Action) -> Result<(), String> {
        let page = self.page();
        match action {
            Action::Rotate => self.apply(Op::Rotate { pages: vec![page], degrees: 90, absolute: false }),
            Action::Delete => {
                let count = self.editor()?.page_count();
                if count <= 1 {
                    return Err("Can’t delete the only page".into());
                }
                let mut picks = self.editor()?.picks();
                picks.remove(page);
                self.apply(Op::SetPages { picks, options: Default::default() })?;
                if page + 1 >= count {
                    self.goto(page.saturating_sub(1));
                }
                Ok(())
            }
            Action::Duplicate => {
                let mut picks = self.editor()?.picks();
                let pick = picks[page];
                picks.insert(page + 1, pick);
                self.apply(Op::SetPages { picks, options: Default::default() })
            }
            Action::Earlier => {
                if page == 0 {
                    return Ok(());
                }
                let mut picks = self.editor()?.picks();
                picks.swap(page - 1, page);
                self.apply(Op::SetPages { picks, options: Default::default() })?;
                self.goto(page - 1);
                Ok(())
            }
            Action::Later => {
                let count = self.editor()?.page_count();
                if page + 1 >= count {
                    return Ok(());
                }
                let mut picks = self.editor()?.picks();
                picks.swap(page, page + 1);
                self.apply(Op::SetPages { picks, options: Default::default() })?;
                self.goto(page + 1);
                Ok(())
            }
            Action::Insert => {
                let [w, h] = self.layout.sizes.get(page).map_or([595., 842.], |s| [f64::from(s.w), f64::from(s.h)]);
                let src = reader_ops::edit::source(Arc::new(reader_ops::Bytes::Owned(reader_ops::edit::blank_pdf(w, h))), None, None, 1)
                    .map_err(|e| e.to_string())?;
                let ed = self.editor()?;
                let source = ed.add_source(Arc::new(src));
                let mut picks = ed.picks();
                picks.insert(page + 1, reader_ops::edit::Pick { source, page: 0, rotate: 0 });
                self.apply(Op::SetPages { picks, options: Default::default() })?;
                self.goto(page + 1);
                Ok(())
            }
        }
    }
}
