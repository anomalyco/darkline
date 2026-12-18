//! Activation and submission of fillable form fields in the mobile view.

use super::*;
use reader_ops::edit::forms::{self, FormField, Kind, Value};

struct Hit {
    field: FormField,
    on: Option<String>,
    widget_read_only: bool,
}

fn hit_rect(rect: [f64; 4], p: Point) -> bool {
    let x0 = rect[0].min(rect[2]);
    let x1 = rect[0].max(rect[2]);
    let y0 = rect[1].max(rect[3]);
    let y1 = rect[1].min(rect[3]);
    let x = f64::from(p.x);
    let y = f64::from(p.y);
    x >= x0 && x <= x1 && y >= y1 && y <= y0
}

impl MobileView {
    fn form_hit(&mut self, page: usize, p: Point) -> Option<Hit> {
        if self.doc.as_ref()?.form_fields(page) == 0 {
            return None;
        }
        let fields = {
            let editor = self.editor().ok()?;
            forms::fields(&*editor)
        };
        for field in fields {
            for widget in &field.widgets {
                if widget.page != Some(page) || !widget.is_visible() || !hit_rect(widget.rect, p) {
                    continue;
                }
                return Some(Hit { on: widget.on.clone(), widget_read_only: widget.read_only, field });
            }
        }
        None
    }

    pub(super) fn activate_field(&mut self, page: usize, p: Point) -> bool {
        let Some(hit) = self.form_hit(page, p) else {
            return false;
        };
        let field = &hit.field;
        if field.read_only || hit.widget_read_only || !field.kind.is_fillable() {
            return true;
        }
        match &field.kind {
            Kind::Text { .. } => {
                let name = field.name.clone();
                if self.field.as_deref() != Some(name.as_str()) {
                    let text = match &field.value {
                        Value::Text(s) => s.clone(),
                        _ => String::new(),
                    };

                    self.input = rune::TextEdit::new(text);
                    self.show(Some(Sheet::Input));
                    self.field = Some(name);
                    self.error = None;
                }
            }
            Kind::Check | Kind::Radio => {
                let on = hit
                    .on
                    .clone()
                    .or_else(|| match &field.value {
                        Value::On(Some(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .filter(|s| s != "Off")
                    .unwrap_or_else(|| String::from("Yes"));
                let same = match (&hit.on, &field.value) {
                    (Some(w), Value::On(Some(cur))) => w == cur,
                    (None, Value::On(Some(_))) => true,
                    _ => false,
                };
                let value = if matches!(&field.kind, Kind::Radio) || !same { Value::On(Some(on)) } else { Value::On(None) };
                match self.apply(Op::SetFields { values: vec![(field.field, value)] }) {
                    Ok(()) => self.error = None,
                    Err(err) => self.error = Some(err),
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn submit_field(&mut self) -> Result<(), String> {
        let Some(name) = self.field.clone() else {
            return Ok(());
        };
        let text = self.input.text.clone();
        let field = {
            let editor = self.editor()?;
            forms::fields(&*editor).into_iter().find(|f| f.name == name && matches!(&f.kind, Kind::Text { .. }))
        };
        let Some(field) = field else {
            self.field = None;

            return Ok(());
        };
        if field.read_only {
            self.field = None;

            return Ok(());
        }
        if matches!(&field.value, Value::Text(cur) if *cur == text) {
            self.field = None;

            self.error = None;
            return Ok(());
        }
        let r = field.field;
        match self.apply(Op::SetFields { values: vec![(r, Value::Text(text))] }) {
            Ok(()) => {
                self.field = None;

                self.error = None;
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }
}
