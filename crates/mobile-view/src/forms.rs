//! Activation and submission of fillable form fields in the mobile view.

use super::*;
use reader_ops::edit::forms::{self, FormField, Kind, Value};

struct Hit {
    field: FormField,
    widget: forms::Widget,
}

/// How the inline editor presents the text field being filled.
#[derive(Clone, Default)]
pub(super) struct TextOptions {
    pub multiline: bool,
    pub password: bool,
    pub max_len: Option<usize>,
    pub label: String,
    pub size: f32,
}

/// A combo or list box open for choosing options.
#[derive(Clone)]
pub(super) struct Choice {
    pub name: String,
    pub label: String,
    pub options: Vec<(String, String)>,
    pub selected: Vec<String>,
    pub multi: bool,
    pub editable: bool,
}

fn bounds(rect: [f64; 4]) -> (f64, f64, f64, f64) {
    (rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3]))
}

fn hit_rect(rect: [f64; 4], p: Point, pad: f64) -> bool {
    let (x0, y0, x1, y1) = bounds(rect);
    let x = f64::from(p.x);
    let y = f64::from(p.y);
    x >= x0 - pad && x <= x1 + pad && y >= y0 - pad && y <= y1 + pad
}

/// Distance from `p` to a box's edge, and to its middle.
fn distance(rect: [f64; 4], p: Point) -> (f64, f64) {
    let (x0, y0, x1, y1) = bounds(rect);
    let (x, y) = (f64::from(p.x), f64::from(p.y));
    let dx = (x0 - x).max(x - x1).max(0.0);
    let dy = (y0 - y).max(y - y1).max(0.0);
    ((dx * dx + dy * dy).sqrt(), ((x - (x0 + x1) * 0.5).powi(2) + (y - (y0 + y1) * 0.5).powi(2)).sqrt())
}

impl MobileView {
    pub(super) fn field_rect(&self, (page, r): (usize, Rect)) -> Rect {
        let origin = self.layout.to_view(page, Point::new(r.x0, r.y0));
        Rect::from_xywh(origin.x - self.scroll[0], origin.y - self.scroll[1], r.width() * self.zoom(), r.height() * self.zoom())
    }

    // Follow the visual viewport as the keyboard rises. Move the page and the editor
    // together, and only by the distance needed to expose the actual widget.
    pub(super) fn reveal_field(&mut self) -> bool {
        let Some(at) = self.field_at else { return false };
        let r = self.field_rect(at);
        let top = self.view_insets()[0] + 64.;
        let last = (self.viewport[1] - self.view_insets()[2] - 12. - r.height()).max(top);
        let dy = r.y0 - r.y0.clamp(top, last);
        let before = self.scroll;
        self.pan(0., dy);
        self.scroll != before
    }

    pub(super) fn clear_form(&mut self) {
        self.field = None;
        self.field_at = None;
        self.field_options = Default::default();
        self.choice = None;
    }

    fn end_field(&mut self) {
        self.field = None;
        self.field_at = None;
        self.field_options = Default::default();
    }

    fn form_hit(&mut self, page: usize, p: Point) -> Option<Hit> {
        if self.doc.as_ref()?.form_fields(page) == 0 {
            return None;
        }
        let fields = {
            let editor = self.editor().ok()?;
            forms::fields(&*editor)
        };
        let active = |field: &FormField| {
            !field.read_only
                && match &field.kind {
                    Kind::Text { .. } | Kind::Check | Kind::Radio | Kind::Combo { .. } | Kind::List { .. } => true,
                    Kind::PushButton => !field.actions.is_empty(),
                    _ => false,
                }
        };
        let hit = |field: &FormField, widget: &forms::Widget| Hit {
            widget: widget.clone(),
            field: field.clone(),
        };
        // The topmost widget under the finger takes the tap.
        for field in fields.iter().rev() {
            if !active(field) {
                continue;
            }
            for widget in field.widgets.iter().rev() {
                if widget.page == Some(page) && widget.is_visible() && !widget.read_only && hit_rect(widget.rect, p, 0.0) {
                    return Some(hit(field, widget));
                }
            }
        }
        // Small widgets take a tap within 44 points of their side, unless a link is right there.
        let on_link = self.doc.as_ref().is_some_and(|doc| {
            doc.links(page).iter().any(|link| {
                let (x0, y0, x1, y1) = bounds([link.rect[0] as f64, link.rect[1] as f64, link.rect[2] as f64, link.rect[3] as f64]);
                let (x, y) = (f64::from(p.x), f64::from(p.y));
                x >= x0 && x <= x1 && y >= y0 && y <= y1
            })
        });
        if on_link {
            return None;
        }
        let pad = f64::from(22.0 / self.zoom().max(f32::EPSILON));
        let mut best: Option<(f64, f64, Hit)> = None;
        for field in fields.iter().rev() {
            if !active(field) {
                continue;
            }
            for widget in field.widgets.iter().rev() {
                if widget.page != Some(page) || !widget.is_visible() || widget.read_only || !hit_rect(widget.rect, p, pad) {
                    continue;
                }
                let (gap, mid) = distance(widget.rect, p);
                if best.as_ref().is_none_or(|(b, m, _)| gap < *b || (gap == *b && mid < *m)) {
                    best = Some((gap, mid, hit(field, widget)));
                }
            }
        }
        best.map(|(_, _, hit)| hit)
    }

    pub(super) fn activate_field(&mut self, page: usize, p: Point) -> bool {
        let Some(hit) = self.form_hit(page, p) else {
            return false;
        };
        let field = &hit.field;
        if matches!(&field.kind, Kind::PushButton) {
            if field.read_only || hit.widget.read_only {
                return true;
            }
            let actions = self.doc.as_ref().map_or_else(Vec::new, |doc| doc.widget_actions(page, hit.widget.annot.num));
            let mut handled = false;
            for target in actions {
                handled |= self.follow_target(target);
            }
            return handled;
        }
        if field.read_only || hit.widget.read_only || !field.kind.is_fillable() {
            return true;
        }
        let (x0, y0, x1, y1) = bounds(hit.widget.rect);
        let rect = Rect::new(x0 as f32, y0 as f32, x1 as f32, y1 as f32);
        let at = (page, rect);
        let size = |s: &Self, text: &str| s.edit.as_ref().map_or(12., |edit| forms::text_size(edit, field, &hit.widget, text) as f32);
        match &field.kind {
            Kind::Text { multiline, password, .. } => {
                let name = field.name.clone();
                if self.field.as_deref() != Some(name.as_str()) {
                    let text = match &field.value {
                        Value::Text(s) => s.clone(),
                        _ => String::new(),
                    };
                    let options = TextOptions {
                        size: size(self, &text),
                        multiline: *multiline,
                        password: *password,
                        max_len: field.max_len,
                        label: field.label.clone().unwrap_or_else(|| name.clone()),
                    };
                    self.input = rune::TextEdit::new(text);
                    self.input.focused = true;
                    self.show(Some(Sheet::Input));
                    self.choice = None;
                    self.field = Some(name);
                    self.field_at = Some(at);
                    self.field_options = options;
                    self.error = None;
                }
            }
            Kind::Combo { editable } => self.open_choice(field, at, size(self, ""), false, *editable),
            Kind::List { multi } => self.open_choice(field, at, size(self, ""), *multi, false),
            Kind::Check | Kind::Radio => {
                let on = hit.widget
                    .on
                    .clone()
                    .or_else(|| match &field.value {
                        Value::On(Some(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .filter(|s| s != "Off")
                    .unwrap_or_else(|| String::from("Yes"));
                let same = match (&hit.widget.on, &field.value) {
                    (Some(w), Value::On(Some(cur))) => w == cur,
                    (None, Value::On(Some(_))) => true,
                    _ => false,
                };
                let value = if matches!(&field.kind, Kind::Radio) || !same { Value::On(Some(on)) } else { Value::On(None) };
                if value == field.value {
                    return true;
                }
                match self.apply(Op::SetFields { values: vec![(field.field, value)] }) {
                    Ok(()) => self.error = None,
                    Err(err) => self.error = Some(err),
                }
            }
            _ => {}
        }
        true
    }

    fn open_choice(&mut self, field: &FormField, at: (usize, Rect), size: f32, multi: bool, editable: bool) {
        let selected = match &field.value {
            Value::Choice(c) => c.clone(),
            _ => Vec::new(),
        };
        let choice = Choice {
            name: field.name.clone(),
            label: field.label.clone().unwrap_or_else(|| field.name.clone()),
            options: field.options.clone(),
            selected: selected.clone(),
            multi,
            editable,
        };
        let text = if editable { selected.first().cloned().unwrap_or_default() } else { String::new() };
        self.input = rune::TextEdit::new(text);
        self.input.focused = editable;
        self.show(Some(Sheet::Input));
        self.field = None;
        self.field_at = Some(at);
        self.field_options = TextOptions { size, label: choice.label.clone(), ..Default::default() };
        self.choice = Some(choice);
        self.error = None;
    }

    pub(super) fn choose_option(&mut self, index: usize) {
        let (multi, editable) = match self.choice.as_ref() {
            Some(c) => (c.multi, c.editable),
            None => return,
        };
        let Some((export, _)) = self.choice.as_ref().and_then(|c| c.options.get(index)).cloned() else {
            return;
        };
        if multi {
            let options = self.choice.as_ref().map(|c| c.options.clone()).unwrap_or_default();
            let mut selected = self.choice.as_ref().map(|c| c.selected.clone()).unwrap_or_default();
            if let Some(pos) = selected.iter().position(|x| x == &export) {
                selected.remove(pos);
            } else {
                selected.push(export);
                selected.sort_by_key(|x| options.iter().position(|(e, _)| e == x).unwrap_or(usize::MAX));
            }
            if let Some(choice) = self.choice.as_mut() {
                choice.selected = selected;
            }
            self.error = None;
        } else {
            if editable {
                self.input = rune::TextEdit::new(export.clone());
            }
            if let Err(e) = self.commit_choice(vec![export]) {
                self.report(e);
            }
        }
    }

    pub(super) fn finish_choice(&mut self) -> Result<(), String> {
        let picks = match self.choice.as_ref() {
            Some(c) if c.editable => vec![self.input.text.clone()],
            Some(c) => c.selected.clone(),
            None => return Ok(()),
        };
        self.commit_choice(picks)
    }

    fn commit_choice(&mut self, picks: Vec<String>) -> Result<(), String> {
        let Some(name) = self.choice.as_ref().map(|c| c.name.clone()) else {
            return Ok(());
        };
        let field = {
            let editor = self.editor()?;
            forms::fields(&*editor).into_iter().find(|f| f.name == name)
        };
        let Some(field) = field else {
            self.show(None);
            return Ok(());
        };
        if field.read_only {
            self.show(None);
            self.error = None;
            return Ok(());
        }
        let value = Value::Choice(picks);
        if field.value == value {
            self.show(None);
            self.error = None;
            return Ok(());
        }
        let r = field.field;
        match self.apply(Op::SetFields { values: vec![(r, value)] }) {
            Ok(()) => {
                self.show(None);
                self.error = None;
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub(super) fn finish_form_input(&mut self) {
        let result = if self.field.is_some() {
            self.submit_field()
        } else if self.choice.is_some() {
            self.finish_choice()
        } else if let Some(t) = self.tool {
            self.place_text(t, &self.input.text.clone())
        } else {
            Ok(())
        };
        match result {
            Ok(()) => {
                self.show(None);
                self.tool = None;
                self.error = None;
            }
            Err(e) => self.report(e),
        }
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
            self.end_field();
            return Ok(());
        };
        if field.read_only {
            self.end_field();
            return Ok(());
        }
        let text = match field.max_len.filter(|n| *n > 0) {
            Some(n) => text.chars().take(n).collect(),
            None => text,
        };
        if matches!(&field.value, Value::Text(cur) if *cur == text) {
            self.end_field();
            self.error = None;
            return Ok(());
        }
        let r = field.field;
        match self.apply(Op::SetFields { values: vec![(r, Value::Text(text.clone()))] }) {
            Ok(()) => {
                if let Some(at) = self.field_at {
                    let shown = if self.field_options.password { "*".repeat(text.chars().count()) } else { text };
                    self.committed_field = Some((at, self.field_options.clone(), shown));
                }
                self.end_field();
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
