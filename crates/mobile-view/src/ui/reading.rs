use super::*;
use reader_export::{Block, Pass, plain};

impl MobileView {
    pub(crate) fn prepare_reading(&mut self) -> bool {
        if !self.reading {
            return false;
        }
        let Some(doc) = &self.doc else {
            return false;
        };
        let page = self.page();
        if self.flow.as_ref().is_some_and(|(id, p, _)| *id == doc.id() && *p == page) {
            return false;
        }
        let cancel = reader_core::CancelToken::new();
        let blocks =
            Pass::sample(doc, &cancel).and_then(|pass| reader_export::flow(doc, &[page], &pass, &cancel)).map(|f| f.blocks).unwrap_or_default();
        self.flow = Some((doc.id(), page, blocks));
        true
    }
}
impl<H: Host> Ui<'_, H> {
    pub(super) fn read(&self, doc: &Document) -> El {
        let s = self.s;
        let colors = &kit(s.paper == 2).c;
        let (bg, fg) = if s.paper == 1 {
            (rune::color::hex("#f6eedb").unwrap_or(colors.bg_base), rune::color::hex("#3c2f1d").unwrap_or(colors.text_base))
        } else {
            (colors.bg_base, colors.text_base)
        };
        let mut font = TextStyle::new(s.font_size, 400.);
        font.family = if s.serif { reader_view_core::SERIF } else { rune::Family::Sans };
        font.line_height = (s.font_size * 1.55).round();
        let [w, h] = s.viewport;
        let mut page = col()
            .key(format!("reflow-{}", s.page()))
            .size(w, h)
            .scroll(ScrollSpec::default())
            .center_y()
            .gap(16.)
            .fill(bg)
            .child(el().h(56. + s.insets[0]));
        let width = (w - 44. - s.insets[1] - s.insets[3]).clamp(1., 640.);
        let mut empty = true;
        if let Some((id, p, blocks)) = &s.flow
            && *id == doc.id()
            && *p == s.page()
        {
            for item in blocks {
                let mut style = font;
                let words = match &item.block {
                    Block::Title(v) | Block::Heading { text: v, .. } => {
                        style = TextStyle::new(s.font_size * 1.3, 600.);
                        style.family = font.family;
                        plain(v)
                    }
                    Block::Para(v) | Block::Caption(v) | Block::Footnote { text: v, .. } => plain(v),
                    Block::Code(lines) => lines.join("\n"),
                    Block::List { items, .. } => items.iter().map(|(_, _, v)| plain(v)).collect::<Vec<_>>().join("\n"),
                    Block::Table { rows, .. } => rows.iter().map(|r| r.join("  ")).collect::<Vec<_>>().join("\n"),
                    Block::Figure { alt, .. } => alt.clone(),
                    Block::Page { .. } => continue,
                };
                if !words.trim().is_empty() {
                    page = page.child(text(words).font(style).color(fg).w(width).wrap());
                    empty = false;
                }
            }
        }
        if empty {
            let words = doc.text_page(s.page()).map(|p| p.text()).unwrap_or_default();
            if words.trim().is_empty() {
                page = page.child(self.primary(t::ocr_web_find(), |s| s.show(Some(Sheet::Ocr))));
            } else {
                page = page.child(text(words).font(font).color(fg).w(width).wrap());
            }
        }
        page.child(el().h(80. + s.insets[2]))
    }
}
