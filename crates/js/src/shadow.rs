//! The Rust side of a document's form state while scripts run.
//!
//! A script sees `getField("total").value` and writes it; those reads and writes never touch the
//! document. They land here, in a mirror of every terminal field: its raw value, the formatted
//! text its `/F` handler produced, visibility, flags, colours and choices. At the end of an event
//! the mirror is compared with the snapshot taken before it, and only the fields that actually
//! changed become one [`Op::UpdateForm`](reader_ops::edit::Op::UpdateForm). That is what gives a
//! form event one undo step, one journal entry and one appearance rebuild.
//!
//! The name index is built once per resync: an exact dotted name is one hash lookup, a
//! hierarchical name resolves to its descendants through a precomputed parent/child table, and
//! `getArray()` walks only the children it needs. A document with thousands of fields pays for
//! the table once, not per `getField`.
//!
//! The mirror is also the rollback: cloning it is a few allocations, so a rejected validation or
//! an unanswered prompt restores the exact pre-event state before the caller sees anything.

use std::collections::HashMap;

use reader_ops::edit::EditDoc;
use reader_ops::edit::forms::{
    self, ColorSpec, F_HIDDEN, F_NO_VIEW, F_PRINT, FieldChange, Kind, Value,
};
use reader_ops::pdf::Ref;

/// One field, as scripts see it and as a change writes it back.
#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub field: Ref,
    pub kind: Kind,
    pub value: Value,
    pub default: Option<Value>,
    /// The text the `/F` handler drew (and `/AP /N` holds), when it differs from the raw value.
    pub formatted: Option<String>,
    /// 0 visible, 1 hidden, 2 noPrint, 3 noView.
    pub display: u8,
    pub readonly: bool,
    pub required: bool,
    pub text_color: Option<ColorSpec>,
    pub fill_color: Option<ColorSpec>,
    pub stroke_color: Option<ColorSpec>,
    pub text_size: f64,
    pub font: Option<String>,
    pub caption: Option<String>,
    pub options: Vec<(String, String)>,
    pub selected: Vec<usize>,
    pub label: Option<String>,
    pub page: Option<usize>,
    pub rect: [f64; 4],
    pub max_len: Option<usize>,
    pub multiline: bool,
    pub password: bool,
    pub comb: bool,
    pub editable: bool,
    pub multi: bool,
    /// The on-states of the widgets, in widget order (check boxes and radio groups).
    pub on_states: Vec<String>,
    /// The widget annotations themselves, for widget-level additional actions.
    pub widgets: Vec<Ref>,
    /// This field's place in `/CO`, or `None`.
    pub calc_order: Option<usize>,
}

impl Field {
    fn from_form(f: &forms::FormField, calc_order: Option<usize>) -> Field {
        let widget = f.widgets.first();
        let mut display = 0;
        if let Some(w) = widget {
            if w.annot_flags & F_NO_VIEW != 0 {
                display = 3;
            } else if w.annot_flags & F_HIDDEN != 0 {
                display = 1;
            } else if w.annot_flags & F_PRINT == 0 {
                display = 2;
            }
        }
        let (font, text_size) = parse_font(f.default_appearance.as_deref());
        let (multiline, password, comb) = match f.kind {
            Kind::Text {
                multiline,
                password,
                comb,
            } => (multiline, password, comb),
            _ => (false, false, false),
        };
        let (editable, multi) = match f.kind {
            Kind::Combo { editable } => (editable, false),
            Kind::List { multi } => (false, multi),
            _ => (false, false),
        };
        Field {
            name: f.name.clone(),
            field: f.field,
            kind: f.kind.clone(),
            value: f.value.clone(),
            default: f.default.clone(),
            formatted: None,
            display,
            readonly: f.read_only,
            required: f.required,
            text_color: None,
            fill_color: widget.and_then(|w| {
                w.background
                    .map(|c| ColorSpec::Rgb(c[0] as f32, c[1] as f32, c[2] as f32))
            }),
            stroke_color: widget.and_then(|w| {
                w.border
                    .map(|c| ColorSpec::Rgb(c[0] as f32, c[1] as f32, c[2] as f32))
            }),
            text_size,
            font,
            caption: widget.and_then(|w| w.caption.clone()),
            options: f.options.clone(),
            selected: f.selected.clone(),
            label: f.label.clone(),
            page: widget.and_then(|w| w.page),
            rect: widget.map(|w| w.rect).unwrap_or([0.0; 4]),
            max_len: f.max_len,
            multiline,
            password,
            comb,
            editable,
            multi,
            on_states: f.widgets.iter().filter_map(|w| w.on.clone()).collect(),
            widgets: f.widgets.iter().map(|w| w.annot).collect(),
            calc_order,
        }
    }

    /// The text a script reads for this field: the raw value, formatted for the field's kind.
    pub fn text(&self) -> String {
        match &self.value {
            Value::Text(text) => text.clone(),
            Value::On(Some(on)) => on.clone(),
            Value::On(None) => "Off".to_string(),
            Value::Choice(list) if list.len() == 1 => list[0].clone(),
            Value::Choice(list) => list.join(","),
        }
    }

    /// The display text: the `/F` handler's output when there is one, else the value.
    pub fn display_text(&self) -> String {
        self.formatted.clone().unwrap_or_else(|| self.text())
    }

    /// Whether widget `index` is checked.
    pub fn is_checked(&self, index: usize) -> bool {
        match (&self.value, self.on_states.get(index)) {
            (Value::On(Some(on)), Some(state)) => on == state,
            _ => false,
        }
    }

    pub fn default_checked(&self, index: usize) -> bool {
        match (&self.default, self.on_states.get(index)) {
            (Some(Value::On(Some(on))), Some(state)) => on == state,
            _ => false,
        }
    }
}

/// The `/DA` string's font resource name and size (`/Helv 9 Tf`), size 0 meaning "fit the box".
fn parse_font(da: Option<&str>) -> (Option<String>, f64) {
    let Some(da) = da else { return (None, 0.0) };
    let tokens: Vec<&str> = da.split_whitespace().collect();
    for (i, token) in tokens.iter().enumerate() {
        if *token == "Tf" && i >= 2 {
            let size = tokens[i - 1].parse::<f64>().unwrap_or(0.0);
            return (
                Some(tokens[i - 2].trim_start_matches('/').to_string()),
                size,
            );
        }
    }
    (None, 0.0)
}

/// Every field, its name index and the calculation order.
#[derive(Clone, Debug, Default)]
pub struct Shadow {
    pub fields: Vec<Field>,
    /// Exact dotted name to field index.
    pub by_name: HashMap<String, usize>,
    /// Parent index, when the field's name is under another field's.
    pub parent: Vec<Option<usize>>,
    /// Direct children, by parent index.
    pub children: Vec<Vec<usize>>,
    /// `/CO` order, as field indices.
    pub order: Vec<usize>,
    /// Fields written since the snapshot.
    pub touched: Vec<bool>,
    /// A field value (not merely a visual property) was written since the snapshot.
    pub value_touched: bool,
    /// The document is certified read-only (`/DocMDP /P = 1`).
    pub readonly: bool,
}

impl Shadow {
    /// Read the whole form once.
    pub fn from_doc(doc: &EditDoc) -> Shadow {
        let forms = forms::fields(doc);
        let order_refs = forms::calculation_order(doc);
        let mut order_of: HashMap<Ref, usize> = HashMap::new();
        for (i, r) in order_refs.iter().enumerate() {
            order_of.entry(*r).or_insert(i);
        }
        let fields: Vec<Field> = forms
            .iter()
            .map(|f| Field::from_form(f, order_of.get(&f.field).copied()))
            .collect();
        let mut shadow = Shadow {
            touched: vec![false; fields.len()],
            fields,
            ..Shadow::default()
        };
        shadow.reindex();
        shadow.readonly = forms::certification(doc) == Some(1);
        shadow.order = order_refs
            .iter()
            .filter_map(|r| shadow.fields.iter().position(|f| f.field == *r))
            .collect();
        if shadow.order.is_empty() {
            shadow.order = shadow
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| f.calc_order.is_some())
                .map(|(i, _)| i)
                .collect();
        }
        shadow
    }

    /// Rebuild the name and hierarchy indexes (after the field vector settles).
    fn reindex(&mut self) {
        self.by_name.clear();
        for (i, field) in self.fields.iter().enumerate() {
            self.by_name.entry(field.name.clone()).or_insert(i);
        }
        self.parent = vec![None; self.fields.len()];
        self.children = vec![Vec::new(); self.fields.len()];
        for i in 0..self.fields.len() {
            let name = self.fields[i].name.clone();
            if let Some(dot) = name.rfind('.')
                && let Some(&p) = self.by_name.get(&name[..dot])
            {
                self.parent[i] = Some(p);
                self.children[p].push(i);
            }
        }
    }

    /// Refresh from the document, keeping a formatted display whose raw value is unchanged.
    pub fn resync(&mut self, doc: &EditDoc) {
        let mut fresh = Shadow::from_doc(doc);
        for field in &mut fresh.fields {
            if let Some(old) = self
                .by_name
                .get(&field.name)
                .and_then(|&i| self.fields.get(i))
                && old.value == field.value
            {
                field.formatted = old.formatted.clone();
            }
        }
        fresh.touched = vec![false; fresh.fields.len()];
        *self = fresh;
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// A field by exact name, or by the widget suffix `name.N` / `name#N`, or — as the reference
    /// reader accepts — by a suffix of a hierarchical name.
    pub fn find(&self, name: &str) -> Option<usize> {
        if let Some(&i) = self.by_name.get(name) {
            return Some(i);
        }
        // `a.b` names a hierarchical field; `a.0` and `a#0` name one of its widgets.
        if let Some(dot) = name.rfind('.')
            && dot + 1 < name.len()
            && name[dot + 1..].chars().all(|c| c.is_ascii_digit())
            && let Some(&i) = self.by_name.get(&name[..dot])
        {
            return Some(i);
        }
        if let Some(hash) = name.rfind('#')
            && hash + 1 < name.len()
            && name[hash + 1..].chars().all(|c| c.is_ascii_digit())
            && let Some(&i) = self.by_name.get(&name[..hash])
        {
            return Some(i);
        }
        // The reference reader falls back to "the field whose name ends with .name".
        let suffix = format!(".{name}");
        let mut best: Option<usize> = None;
        for (i, field) in self.fields.iter().enumerate() {
            if field.name.ends_with(&suffix) && best.is_none() {
                best = Some(i);
            }
        }
        best
    }

    /// The terminal descendants of a field (itself when it has none), for `getArray()`.
    pub fn descendants(&self, index: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![index];
        let mut seen = vec![false; self.fields.len()];
        while let Some(i) = stack.pop() {
            if seen[i] {
                continue;
            }
            seen[i] = true;
            if self.children[i].is_empty() {
                out.push(i);
            } else {
                for &child in self.children[i].iter().rev() {
                    stack.push(child);
                }
            }
        }
        out
    }

    pub fn clear_touched(&mut self) {
        self.touched.iter_mut().for_each(|t| *t = false);
        self.value_touched = false;
    }

    /// Write a value; true when it changed.
    pub fn set_value(&mut self, index: usize, value: Value) -> bool {
        let Some(field) = self.fields.get_mut(index) else {
            return false;
        };
        if field.value == value {
            return false;
        }
        field.value = value;
        field.formatted = None;
        self.touched[index] = true;
        self.value_touched = true;
        true
    }

    /// Set the formatted display only (an `/F` handler's result), without a `/V` change.
    pub fn set_formatted(&mut self, index: usize, text: Option<String>, touch: bool) -> bool {
        let Some(field) = self.fields.get_mut(index) else {
            return false;
        };
        if field.formatted == text {
            return false;
        }
        field.formatted = text;
        if touch {
            self.touched[index] = true;
        }
        true
    }

    /// The one `Op::UpdateForm` body this shadow differs from `base` by: only touched fields.
    pub fn diff(&self, base: &Shadow) -> Vec<FieldChange> {
        let mut changes = Vec::new();
        for (i, field) in self.fields.iter().enumerate() {
            if !self.touched.get(i).copied().unwrap_or(false) {
                continue;
            }
            let Some(old) = base.fields.get(i) else {
                continue;
            };
            let mut change = FieldChange {
                field: field.field,
                value: None,
                formatted: None,
                display: None,
                readonly: None,
                required: None,
                text_color: None,
                fill_color: None,
                stroke_color: None,
                text_size: None,
                caption: None,
                options: None,
            };
            let mut any = false;
            if field.value != old.value {
                change.value = Some(field.value.clone());
                any = true;
            }
            if field.formatted != old.formatted {
                change.formatted = Some(field.formatted.clone());
                any = true;
            }
            if field.display != old.display {
                change.display = Some(field.display);
                any = true;
            }
            if field.readonly != old.readonly {
                change.readonly = Some(field.readonly);
                any = true;
            }
            if field.required != old.required {
                change.required = Some(field.required);
                any = true;
            }
            if field.text_color != old.text_color {
                change.text_color = Some(field.text_color);
                any = true;
            }
            if field.fill_color != old.fill_color {
                change.fill_color = Some(field.fill_color);
                any = true;
            }
            if field.stroke_color != old.stroke_color {
                change.stroke_color = Some(field.stroke_color);
                any = true;
            }
            if field.text_size != old.text_size {
                change.text_size = Some(field.text_size);
                any = true;
            }
            if field.caption != old.caption {
                change.caption = Some(field.caption.clone().unwrap_or_default());
                any = true;
            }
            if field.options != old.options {
                change.options = Some(field.options.clone());
                any = true;
            }
            if any {
                changes.push(change);
            }
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::parse_font;

    #[test]
    fn reads_the_default_appearance() {
        assert_eq!(
            parse_font(Some("/Helv 9 Tf 0 g")),
            (Some("Helv".into()), 9.0)
        );
        assert_eq!(parse_font(Some("/Helv 0 Tf")), (Some("Helv".into()), 0.0));
        assert_eq!(parse_font(None), (None, 0.0));
    }
}
