//! `form`: author, fill, edit, delete and flatten AcroForm fields. Coordinates are page space
//! (points from the displayed top-left, as every command takes them); values and appearances are
//! written together so other viewers show them without regenerating anything.

use super::edit::{EditFiles, edit_each, edit_each_saved, edit_each_with};
use crate::Global;
use crate::input::{Input, parse_pages};
use crate::out::{Fail, line, note, print_json, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_core::CancelToken;
use reader_export::BlankKind;
use reader_ops::edit::{EditDoc, Op};
use reader_ops::edit::form_author::{ButtonImage, CheckStyle, ChoiceOption, FieldKindSpec, FieldPatch, FieldSpec, LookPatch, RadioOption, TabOrder, WidgetLook};
use reader_ops::edit::script_author::FieldScriptEvent;
use reader_ops::edit::{FontSpec, SaveMode, SaveOptions, StandardFont};
use reader_ops::edit::forms;
use reader_ops::par_map;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;

#[derive(Args, Debug)]
pub struct FormArgs {
    #[command(subcommand)]
    pub action: FormAction,
}

#[derive(Subcommand, Debug)]
pub enum FormAction {
    /// Add a field: text, multiline, password, comb, checkbox, radio, combo, list, button or signature.
    Add(AddArgs),
    /// Find the blanks of a form that has no fields (empty cells, lines to write on, boxes to
    /// tick) and list them; with -o or --in-place, make them fields to fill.
    Detect(DetectArgs),
    /// Fill fields with values.
    Fill(FillArgs),
    /// Change a field's name, label, box, flags, choices or look.
    Edit(EditArgs),
    /// Remove fields.
    Delete(DeleteArgs),
    /// Bake field appearances into the page content and remove the fields.
    Flatten(FlattenArgs),
    /// Add another widget for a field (another page's copy of it).
    AddWidget(AddWidgetArgs),
    /// Set the order Tab moves through pages' fields (/Tabs).
    TabOrder(TabOrderArgs),
    /// Remove every script (and the calculation order, and XFA) as a rewrite.
    StripScripts(StripScriptsArgs),
    /// Set or remove a field's or button's script.
    Script(crate::cmd::script::FieldScriptArgs),
    /// Set or clear the calculation order (/AcroForm /CO).
    CalcOrder(crate::cmd::script::CalcOrderArgs),
}

pub fn form(a: &FormArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        FormAction::Add(x) => add(x, g),
        FormAction::Detect(x) => detect(x, g),
        FormAction::Fill(x) => fill(x, g),
        FormAction::Edit(x) => edit(x, g),
        FormAction::Delete(x) => delete(x, g),
        FormAction::Flatten(x) => flatten(x, g),
        FormAction::AddWidget(x) => add_widget(x, g),
        FormAction::TabOrder(x) => tab_order(x, g),
        FormAction::StripScripts(x) => strip_scripts(x, g),
        FormAction::Script(x) => crate::cmd::script::set_field("form script", x, g),
        FormAction::CalcOrder(x) => crate::cmd::script::set_calc_order("form calc-order", x, g),
    }
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum FieldType {
    Text,
    Multiline,
    Password,
    Comb,
    Checkbox,
    Radio,
    Combo,
    List,
    Button,
    Signature,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum CheckStyleArg {
    Check,
    Cross,
    Circle,
    Square,
    Diamond,
    Star,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum AlignArg {
    Left,
    Center,
    Right,
}

impl AlignArg {
    fn value(self) -> u8 {
        match self {
            AlignArg::Left => 0,
            AlignArg::Center => 1,
            AlignArg::Right => 2,
        }
    }
}

#[derive(Args, Debug)]
pub struct AddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page the field is on (1-based); a radio group takes its buttons' pages instead.
    #[arg(short, long)]
    pub page: Option<usize>,
    /// The field's name (unique in the form; dots make it a child of the field before them).
    #[arg(long)]
    pub name: String,
    /// What kind of field.
    #[arg(long = "type", value_enum)]
    pub kind: FieldType,
    /// The field's box, in page points from the displayed top-left: x,y,w,h.
    #[arg(long = "box", value_name = "X,Y,W,H", allow_hyphen_values = true)]
    pub rect: Option<String>,
    /// A radio button: VALUE@PAGE:X,Y,W,H (repeat for each button; PAGE is 1-based).
    #[arg(long = "radio-option", value_name = "VALUE@PAGE:X,Y,W,H", action = clap::ArgAction::Append)]
    pub radio_options: Vec<String>,
    /// `/TU`: the name shown to people (a tooltip).
    #[arg(long)]
    pub label: Option<String>,
    /// A text field's initial text, or a choice field's selected value.
    #[arg(long = "default")]
    pub default_value: Option<String>,
    /// A check box's on-state, a radio group's selected value, or a choice field's selected value.
    #[arg(long)]
    pub value: Option<String>,
    /// A check box starts checked.
    #[arg(long)]
    pub checked: bool,
    /// A check box's mark.
    #[arg(long, value_enum, default_value_t = CheckStyleArg::Check)]
    pub check_style: CheckStyleArg,
    /// A combo or list box's choices (A,B,...); each is both its export value and its text.
    #[arg(long, value_delimiter = ',')]
    pub options: Vec<String>,
    /// A text field's `/MaxLen` (a comb needs one per cell).
    #[arg(long)]
    pub max_len: Option<usize>,
    /// A combo box the reader can type in.
    #[arg(long)]
    pub editable: bool,
    /// A list box that takes several values.
    #[arg(long)]
    pub multi: bool,
    #[arg(long)]
    pub read_only: bool,
    #[arg(long)]
    pub required: bool,
    /// Hide it: its widgets don't show, print or take input (/F hidden bit).
    #[arg(long)]
    pub hidden: bool,
    /// A submit doesn't send its value (/Ff no-export bit).
    #[arg(long)]
    pub no_export: bool,
    /// Text alignment.
    #[arg(long, value_enum, default_value_t = AlignArg::Left)]
    pub align: AlignArg,
    /// Text size in points; 0 fits the text to the box.
    #[arg(long, default_value_t = 12.0)]
    pub font_size: f64,
    /// Text colour: #rrggbb, r,g,b (0..1), or black, white, grey, red, blue, green.
    #[arg(long)]
    pub color: Option<String>,
    /// Background colour, or `none`.
    #[arg(long)]
    pub bg: Option<String>,
    /// Border colour, or `none`.
    #[arg(long)]
    pub border: Option<String>,
    /// Border width in points (default 1; 0 for a picture button).
    #[arg(long)]
    pub border_width: Option<f64>,
    /// A push button's caption.
    #[arg(long)]
    pub caption: Option<String>,
    /// A picture on a push button (`--type button`): PNG, JPEG, SVG or a PDF page.
    #[arg(long, value_name = "PATH")]
    pub image: Option<String>,
    /// The page of a PDF `--image` (1-based).
    #[arg(long = "image-page", default_value_t = 1)]
    pub image_page: usize,
    /// The text's font: a standard font's name (Helvetica, Times-Roman, Courier-Bold...) or a
    /// system family.
    #[arg(long)]
    pub font: Option<String>,
    /// A TTF, OTF or collection to embed (subsetted) for the text instead.
    #[arg(long, value_name = "PATH")]
    pub font_file: Option<String>,
    /// The face's index in a collection (0 is the first).
    #[arg(long, default_value_t = 0)]
    pub font_index: u32,
    /// A script for the field's /A (a push button's action).
    #[arg(long, value_name = "JS")]
    pub action_script: Option<String>,
    /// A script for the field's /AA /V.
    #[arg(long, value_name = "JS")]
    pub validate_script: Option<String>,
    /// A script for the field's /AA /C.
    #[arg(long, value_name = "JS")]
    pub calculate_script: Option<String>,
    /// A script for the field's /AA /F.
    #[arg(long, value_name = "JS")]
    pub format_script: Option<String>,
    /// A script for the field's /AA /K.
    #[arg(long, value_name = "JS")]
    pub keystroke_script: Option<String>,
}

fn box_of(s: &str) -> Result<[f64; 4], Fail> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("--box `{s}` is not x,y,w,h")))?;
    match v[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Ok([x, y, x + w, y + h]),
        _ => Err(Fail::usage("--box takes x,y,w,h with a positive width and height")),
    }
}

fn radio_option(s: &str) -> Result<RadioOption, Fail> {
    let (value, rest) = s.rsplit_once('@').ok_or_else(|| Fail::usage(format!("--radio-option `{s}` is not VALUE@PAGE:X,Y,W,H")))?;
    if value.is_empty() {
        return Err(Fail::usage("a radio option needs a value before @"));
    }
    let (page, rect) = rest.split_once(':').ok_or_else(|| Fail::usage(format!("--radio-option `{s}` is not VALUE@PAGE:X,Y,W,H")))?;
    let page = page.trim().parse::<usize>().map_err(|_| Fail::usage(format!("--radio-option `{s}`: `{page}` is not a page number")))?;
    if page == 0 {
        return Err(Fail::usage("radio option pages are 1-based"));
    }
    Ok(RadioOption { page: page - 1, rect: box_of(rect)?, value: value.to_string() })
}

fn colour(s: &str) -> Result<Option<[f64; 3]>, Fail> {
    if s.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let named = match s.to_ascii_lowercase().as_str() {
        "black" => Some([0.0, 0.0, 0.0]),
        "white" => Some([1.0, 1.0, 1.0]),
        "grey" | "gray" => Some([0.5, 0.5, 0.5]),
        "red" => Some([1.0, 0.0, 0.0]),
        "green" => Some([0.0, 0.6, 0.0]),
        "blue" => Some([0.0, 0.0, 1.0]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(Some(c));
    }
    if let Some(h) = s.strip_prefix('#')
        && h.len() == 6
    {
        let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map(|v| v as f64 / 255.0).map_err(|_| Fail::usage(format!("--color `{s}` is not #rrggbb")));
        return Ok(Some([c(0)?, c(2)?, c(4)?]));
    }
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("`{s}` is not a colour")))?;
    match v[..] {
        [r, g, b] => Ok(Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)])),
        _ => Err(Fail::usage(format!("`{s}` is not r,g,b or #rrggbb"))),
    }
}

/// A field text font from its flags: a file to embed, or a standard font's name or a system
/// family's; none leaves it Helvetica.
fn font_spec(font: &Option<String>, file: &Option<String>, index: u32) -> Result<Option<FontSpec>, Fail> {
    if let Some(path) = file {
        crate::confine::read(path)?;
        let bytes = std::fs::read(path).map_err(|e| Fail::usage(format!("couldn't read {path}: {e}")))?;
        if bytes.is_empty() {
            return Err(Fail::usage(format!("{path} is empty")));
        }
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned());
        return Ok(Some(FontSpec::Embedded { bytes: std::sync::Arc::new(bytes), index, name }));
    }
    Ok(font.as_ref().filter(|f| !f.is_empty()).map(|f| match StandardFont::from_name(f) {
        Some(s) => FontSpec::Standard(s),
        None => FontSpec::System(f.clone()),
    }))
}

fn look_of(a: &AddArgs) -> Result<WidgetLook, Fail> {
    let mut l = WidgetLook { font_size: a.font_size, align: a.align.value(), font: font_spec(&a.font, &a.font_file, a.font_index)?, ..Default::default() };
    // A picture is the button's face: no frame around it unless one was asked for.
    if a.image.is_some() {
        l.background = None;
        l.border_color = None;
    }
    l.border_width = a.border_width.unwrap_or(if a.image.is_some() { 0.0 } else { 1.0 });
    if let Some(c) = &a.color {
        l.text_color = colour(c)?.ok_or_else(|| Fail::usage("--color can't be none"))?;
    }
    if let Some(c) = &a.bg {
        l.background = colour(c)?;
    }
    if let Some(c) = &a.border {
        l.border_color = colour(c)?;
    }
    Ok(l)
}

/// A button's picture, read from `path`: its bytes, its name and the PDF page it shows.
fn button_image(path: &str, page: usize, flag: &str) -> Result<ButtonImage, Fail> {
    if page == 0 {
        return Err(Fail::usage(format!("{flag} pages are 1-based")));
    }
    crate::confine::read(path)?;
    let bytes = std::fs::read(path).map_err(|e| Fail::usage(format!("couldn't read {path}: {e}")))?;
    if bytes.is_empty() {
        return Err(Fail::usage(format!("{path} is empty")));
    }
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
    Ok(ButtonImage { name, bytes: std::sync::Arc::new(bytes), src_page: page - 1 })
}

fn check_style(s: CheckStyleArg) -> CheckStyle {
    match s {
        CheckStyleArg::Check => CheckStyle::Check,
        CheckStyleArg::Cross => CheckStyle::Cross,
        CheckStyleArg::Circle => CheckStyle::Circle,
        CheckStyleArg::Square => CheckStyle::Square,
        CheckStyleArg::Diamond => CheckStyle::Diamond,
        CheckStyleArg::Star => CheckStyle::Star,
    }
}

/// Set the script flags on a field just added or edited, in the same edit step.
fn apply_scripts(
    doc: &mut reader_ops::edit::EditDoc,
    field: &str,
    action: &Option<String>,
    validate: &Option<String>,
    calculate: &Option<String>,
    format: &Option<String>,
    keystroke: &Option<String>,
) -> Result<(), Fail> {
    let flags = [
        (FieldScriptEvent::Action, action),
        (FieldScriptEvent::Validate, validate),
        (FieldScriptEvent::Calculate, calculate),
        (FieldScriptEvent::Format, format),
        (FieldScriptEvent::Keystroke, keystroke),
    ];
    for (event, code) in flags {
        if let Some(code) = code {
            doc.apply(Op::SetFieldScript { field: field.to_string(), event, code: Some(code.clone()) }).map_err(Fail::from)?;
        }
    }
    Ok(())
}

fn add(a: &AddArgs, g: &Global) -> Result<(), Fail> {
    if a.page == Some(0) {
        return Err(Fail::usage("pages are 1-based"));
    }
    if a.image.is_some() && a.kind != FieldType::Button {
        return Err(Fail::usage("--image paints a push button's face: add --type button"));
    }
    let l = look_of(a)?;
    let choices = |list: &[String]| -> Vec<ChoiceOption> {
        list.iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| ChoiceOption { export: s.to_string(), display: Some(s.to_string()) })
            .collect()
    };
    let rect = || -> Result<[f64; 4], Fail> {
        a.rect.as_deref().ok_or_else(|| Fail::usage("--box X,Y,W,H says where the field goes")).and_then(box_of)
    };
    let kind = match a.kind {
        FieldType::Text | FieldType::Multiline | FieldType::Password | FieldType::Comb => FieldKindSpec::Text {
            multiline: a.kind == FieldType::Multiline,
            password: a.kind == FieldType::Password,
            comb: a.kind == FieldType::Comb,
            max_len: a.max_len,
            default: a.default_value.clone(),
        },
        FieldType::Checkbox => FieldKindSpec::Check { on_state: a.value.clone().unwrap_or_else(|| "Yes".into()), checked: a.checked, style: check_style(a.check_style) },
        FieldType::Radio => {
            if a.radio_options.is_empty() {
                return Err(Fail::usage("a radio group needs --radio-option VALUE@PAGE:X,Y,W,H (repeat for each button)"));
            }
            let options = a.radio_options.iter().map(|s| radio_option(s)).collect::<Result<Vec<_>, _>>()?;
            FieldKindSpec::Radio { options, selected: a.value.clone() }
        }
        FieldType::Combo => {
            let options = choices(&a.options);
            FieldKindSpec::Combo { options, editable: a.editable, selected: a.value.clone().or_else(|| a.default_value.clone()) }
        }
        FieldType::List => {
            let options = choices(&a.options);
            let selected: Vec<String> = a
                .value
                .clone()
                .or_else(|| a.default_value.clone())
                .map(|s| s.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect())
                .unwrap_or_default();
            if !a.multi && selected.len() > 1 {
                return Err(Fail::usage("a list box without --multi takes one selected value"));
            }
            FieldKindSpec::List { options, multi: a.multi, selected, top_index: 0 }
        }
        FieldType::Button => FieldKindSpec::PushButton {
            caption: a.caption.clone().or_else(|| a.default_value.clone()).unwrap_or_default(),
            image: a.image.as_deref().map(|p| button_image(p, a.image_page, "--image")).transpose()?,
        },
        FieldType::Signature => FieldKindSpec::Signature,
    };
    let page = match a.page {
        Some(p) => p - 1,
        None => match &kind {
            FieldKindSpec::Radio { options, .. } => options.first().map(|o| o.page).ok_or_else(|| Fail::usage("a radio group needs --radio-option"))?,
            _ => return Err(Fail::usage("-p/--page says which page the field is on")),
        },
    };
    let spec = FieldSpec {
        name: a.name.clone(),
        label: a.label.clone(),
        page,
        rect: if a.kind == FieldType::Radio { [0.0, 0.0, 1.0, 1.0] } else { rect()? },
        kind,
        read_only: a.read_only,
        required: a.required,
        hidden: a.hidden,
        no_export: a.no_export,
        look: l,
    };
    edit_each("form", &a.files, g, |_, doc| {
        doc.apply(Op::AddFields { specs: vec![spec.clone()] }).map_err(Fail::from)?;
        apply_scripts(doc, &spec.name, &a.action_script, &a.validate_script, &a.calculate_script, &a.format_script, &a.keystroke_script)?;
        Ok((Default::default(), json!({"added": 1, "name": spec.name, "type": format!("{:?}", a.kind).to_lowercase()}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct DetectArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages to look on (1-based): `2`, `1-3`, `all`.
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Leave these out, by their numbers in the list.
    #[arg(long, value_delimiter = ',', value_name = "N")]
    pub skip: Vec<usize>,
}

/// A blank `form detect` found.
#[derive(Serialize, JsonSchema)]
pub struct DetectedBlank {
    /// Its place in the list, 1-based (`--skip`).
    index: usize,
    /// 1-based.
    page: usize,
    kind: BlankKind,
    /// The name the field gets.
    name: String,
    /// The words on the page that name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// `[x0, y0, x1, y1]` in page points from the displayed top-left.
    rect: [f64; 4],
}

/// `reader.form-blanks/1`
#[derive(Serialize, JsonSchema)]
pub struct FormBlanksDoc {
    schema: String,
    file: String,
    count: usize,
    blanks: Vec<DetectedBlank>,
}

/// The fields `input`'s blanks on `pages` would be, those already fields left out.
fn detected(input: &Input, doc: &EditDoc, pages: &str, threads: usize) -> Result<Vec<FieldSpec>, Fail> {
    let source = input.doc()?;
    let pages = parse_pages(pages, input.page_count()?, false)?;
    let cancel = CancelToken::new();
    let found = par_map(&pages, threads, |&p| reader_export::blanks(source, p, &cancel));
    let blanks = found.into_iter().collect::<reader_core::Result<Vec<_>>>().map_err(Fail::from)?.concat();
    let rotate = reader_ops::edit::page_rotations(doc, blanks.iter().map(|b| b.page));
    Ok(reader_export::blank_fields(&blanks, &forms::fields(doc), &rotate))
}

fn detect(a: &DetectArgs, g: &Global) -> Result<(), Fail> {
    let files = crate::input::expand(&a.files.files)?;
    if !a.skip.is_empty() && files.len() > 1 {
        return Err(Fail::usage("--skip applies to one file at a time"));
    }
    let w = &a.files.write;
    if w.output.is_some() || w.in_place || w.dry_run {
        if w.dry_run && w.output.is_none() && !w.in_place {
            return Err(Fail::usage("--dry-run needs -o or --in-place: without them form detect lists the blanks"));
        }
        return edit_each_with("form", &a.files, g, |input, doc| {
            let mut specs = detected(input, doc, &a.pages, g.threads)?;
            if let Some(n) = a.skip.iter().find(|&&n| n == 0 || n > specs.len()) {
                return Err(Fail::usage(format!("--skip {n}: the list has {}", specs.len())));
            }
            let skip: HashSet<usize> = a.skip.iter().copied().collect();
            let mut n = 0;
            specs.retain(|_| {
                n += 1;
                !skip.contains(&n)
            });
            let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
            if !specs.is_empty() {
                doc.apply(Op::AddFields { specs }).map_err(Fail::from)?;
            }
            let summary = format!("added {} field{}", names.len(), if names.len() == 1 { "" } else { "s" });
            Ok((SaveOptions::default(), json!({"added": names.len(), "names": names}), vec![], Some(summary)))
        });
    }
    if !a.skip.is_empty() {
        return Err(Fail::usage("--skip leaves blanks out of the fields added: give -o or --in-place too"));
    }
    let password = a.files.password.get()?;
    let many = files.len() > 1;
    let mut printed = false;
    crate::input::each_input(&files, password, g.json, |input| {
        let doc = super::edit::open(input, password)?;
        let blanks: Vec<DetectedBlank> = detected(input, &doc, &a.pages, g.threads)?
            .into_iter()
            .enumerate()
            .map(|(i, s)| DetectedBlank {
                index: i + 1,
                page: s.page + 1,
                kind: match s.kind {
                    FieldKindSpec::Check { .. } => BlankKind::Checkbox,
                    FieldKindSpec::Text { multiline: true, .. } => BlankKind::Multiline,
                    _ => BlankKind::Text,
                },
                name: s.name,
                label: s.label,
                rect: s.rect.map(|v| (v * 100.0).round() / 100.0),
            })
            .collect();
        if g.json {
            return print_json(&FormBlanksDoc { schema: schema("form-blanks"), file: input.name.clone(), count: blanks.len(), blanks });
        }
        if blanks.is_empty() {
            note(format!("{}: no blanks found", input.name));
            return Ok(());
        }
        if many {
            line(format!("{}==> {} <==", if printed { "\n" } else { "" }, input.name))?;
            printed = true;
        }
        for b in &blanks {
            let kind = match b.kind {
                BlankKind::Text => "text",
                BlankKind::Multiline => "multiline",
                BlankKind::Checkbox => "checkbox",
            };
            line(format!("{:>4}  p.{:<3} {kind:<10} {}", b.index, b.page, b.name))?;
        }
        Ok(())
    })
}

#[derive(Args, Debug)]
pub struct FillArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// NAME=VALUE (repeat). A check box takes true/false or an on-state; a list box takes one
    /// value or several separated by commas.
    #[arg(long = "set", value_name = "NAME=VALUE", action = clap::ArgAction::Append)]
    pub set: Vec<String>,
    /// A JSON object of {field name: value} instead of --set.
    #[arg(long = "json-values", value_name = "PATH")]
    pub json_values: Option<String>,
    /// Don't run the document's scripts: set the values directly, with no calculation, validation
    /// or formatting.
    #[arg(long)]
    pub no_scripts: bool,
    /// Fix Date.now() for the scripts: epoch milliseconds, or an ISO 8601 date.
    #[arg(long, value_name = "EPOCH_MS|ISO")]
    pub script_date: Option<String>,
    /// Fix Math.random()'s seed for the scripts.
    #[arg(long, default_value_t = 0)]
    pub script_seed: u64,
}

fn value_for(f: &forms::FormField, v: &serde_json::Value) -> Result<forms::Value, Fail> {
    Ok(match &f.kind {
        forms::Kind::Text { .. } => {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => return Err(Fail::usage(format!("{} takes a string", f.name))),
            };
            forms::Value::Text(s)
        }
        forms::Kind::Check => match v {
            serde_json::Value::Null => forms::Value::On(None),
            serde_json::Value::Bool(false) => forms::Value::On(None),
            serde_json::Value::Bool(true) => forms::Value::On(Some(f.widgets.iter().find_map(|w| w.on.clone()).unwrap_or_else(|| "Yes".into()))),
            serde_json::Value::String(s) if s.is_empty() || s == "Off" || s.eq_ignore_ascii_case("false") || s == "0" || s.eq_ignore_ascii_case("no") => forms::Value::On(None),
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("true") || s == "1" || s.eq_ignore_ascii_case("yes") => forms::Value::On(Some(f.widgets.iter().find_map(|w| w.on.clone()).unwrap_or_else(|| "Yes".into()))),
            serde_json::Value::String(s) => forms::Value::On(Some(s.clone())),
            _ => return Err(Fail::usage(format!("{} takes true, false or an on-state", f.name))),
        },
        forms::Kind::Radio => match v {
            serde_json::Value::Null | serde_json::Value::Bool(false) => forms::Value::On(None),
            serde_json::Value::String(s) if s.is_empty() || s == "Off" => forms::Value::On(None),
            serde_json::Value::String(s) if f.widgets.iter().any(|w| w.on.as_deref() == Some(s)) => forms::Value::On(Some(s.clone())),
            _ => {
                let states: Vec<String> = f.widgets.iter().filter_map(|w| w.on.clone()).collect();
                return Err(Fail::usage(format!("{} takes one of {}", f.name, states.join(", "))));
            }
        },
        forms::Kind::Combo { .. } | forms::Kind::List { .. } => {
            let list: Vec<String> = match v {
                serde_json::Value::Null => Vec::new(),
                serde_json::Value::String(s) => {
                    if matches!(f.kind, forms::Kind::List { multi: true }) {
                        s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
                    } else {
                        vec![s.clone()]
                    }
                }
                serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                _ => return Err(Fail::usage(format!("{} takes a choice value", f.name))),
            };
            forms::Value::Choice(list)
        }
        forms::Kind::PushButton | forms::Kind::Signature | forms::Kind::Unknown => return Err(Fail::usage(format!("{} is a button or a signature field: it isn't filled", f.name))),
    })
}

fn fill(a: &FillArgs, g: &Global) -> Result<(), Fail> {
    let mut values: Vec<(String, serde_json::Value)> = Vec::new();
    for s in &a.set {
        let (k, v) = s.split_once('=').ok_or_else(|| Fail::usage(format!("--set `{s}` is not NAME=VALUE")))?;
        values.push((k.trim().to_string(), serde_json::Value::String(v.to_string())));
    }
    if let Some(path) = &a.json_values {
        crate::confine::read(path)?;
        let text = std::fs::read_to_string(path).map_err(|e| Fail::io(format!("{path}: {e}")))?;
        let obj = serde_json::from_str::<serde_json::Value>(&text).map_err(|e| Fail::usage(format!("{path} isn't JSON: {e}")))?;
        let obj = obj.as_object().ok_or_else(|| Fail::usage(format!("{path} holds no JSON object")))?;
        for (k, v) in obj {
            values.push((k.clone(), v.clone()));
        }
    }
    if values.is_empty() {
        return Err(Fail::usage("say what to fill: --set NAME=VALUE, or --json-values PATH"));
    }
    let now_ms = match &a.script_date {
        Some(s) => reader_js::epoch_ms(s).ok_or_else(|| Fail::usage(format!("--script-date `{s}` is not epoch milliseconds or an ISO 8601 date")))?,
        None => 0,
    };
    edit_each("form", &a.files, g, |_, doc| {
        let all = forms::fields(doc);
        let mut set = Vec::new();
        let mut named = Vec::new();
        let mut seen = HashSet::new();
        for (name, v) in &values {
            let f = all.iter().find(|f| &f.name == name).ok_or_else(|| Fail::usage(format!("no form field named {name:?}")))?;
            seen.insert(name.clone());
            let value = value_for(f, v)?;
            set.push((f.field, value.clone()));
            named.push((name.clone(), value));
        }
        // A field named twice is one field filled.
        let mut details = json!({"filled": seen.len(), "fields": seen});
        if a.no_scripts || !reader_js::has_scripts(doc) {
            doc.apply(Op::SetFields { values: set }).map_err(Fail::from)?;
        } else {
            let options = reader_js::FillOptions { now_ms, seed: a.script_seed };
            // Nothing is written unless every value is: a refused or dropped one fails the fill.
            let report = reader_js::fill(doc, &named, &options).map_err(|e| match e.code {
                "validation_failed" => Fail::new("validation_failed", 1, e.to_string()).hint("correct the value, or pass --no-scripts to set it without validation"),
                "invalid_argument" => Fail::usage(e.to_string()),
                other => Fail::new(other, 6, e.to_string()).hint("nothing was written; pass --no-scripts to set the values without the document's scripts"),
            })?;
            details["filled"] = json!(report.filled.len());
            let report = report.json();
            details["values"] = report["filled"].clone();
            details["calculated"] = report["calculated"].clone();
            details["scripts"] = report["scripts"].clone();
        }
        Ok((Default::default(), details, vec![]))
    })
}

#[derive(Args, Debug)]
pub struct EditArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The field to change.
    #[arg(long)]
    pub name: String,
    /// A new name.
    #[arg(long)]
    pub rename: Option<String>,
    /// A new label (/TU); an empty string removes it.
    #[arg(long)]
    pub label: Option<String>,
    /// A new box, page points: x,y,w,h.
    #[arg(long = "box", value_name = "X,Y,W,H", allow_hyphen_values = true)]
    pub rect: Option<String>,
    /// true or false.
    #[arg(long, value_name = "BOOL")]
    pub read_only: Option<String>,
    /// true or false.
    #[arg(long, value_name = "BOOL")]
    pub required: Option<String>,
    /// Hide it or show it: true or false.
    #[arg(long, value_name = "BOOL")]
    pub hidden: Option<String>,
    /// A submit doesn't send its value: true or false.
    #[arg(long, value_name = "BOOL")]
    pub no_export: Option<String>,
    /// New choices (A,B,...), for a combo or list box.
    #[arg(long, value_delimiter = ',')]
    pub options: Vec<String>,
    /// A new /MaxLen.
    #[arg(long)]
    pub max_len: Option<usize>,
    /// A new text size in points (0 fits).
    #[arg(long)]
    pub font_size: Option<f64>,
    /// #rrggbb, r,g,b or a colour name; `none` removes it.
    #[arg(long)]
    pub bg: Option<String>,
    /// #rrggbb, r,g,b or a colour name; `none` removes it.
    #[arg(long)]
    pub border: Option<String>,
    /// #rrggbb, r,g,b or a colour name.
    #[arg(long)]
    pub color: Option<String>,
    /// Points.
    #[arg(long)]
    pub border_width: Option<f64>,
    /// left, center or right.
    #[arg(long, value_enum)]
    pub align: Option<AlignArg>,
    /// A script for the field's /A (a push button's action).
    #[arg(long, value_name = "JS")]
    pub action_script: Option<String>,
    /// A script for the field's /AA /V.
    #[arg(long, value_name = "JS")]
    pub validate_script: Option<String>,
    /// A script for the field's /AA /C.
    #[arg(long, value_name = "JS")]
    pub calculate_script: Option<String>,
    /// A script for the field's /AA /F.
    #[arg(long, value_name = "JS")]
    pub format_script: Option<String>,
    /// A script for the field's /AA /K.
    #[arg(long, value_name = "JS")]
    pub keystroke_script: Option<String>,
    /// A picture to show on a push button: PNG, JPEG, SVG or a PDF page.
    #[arg(long, value_name = "PATH")]
    pub image: Option<String>,
    /// The page of a PDF `--image` (1-based).
    #[arg(long = "image-page", default_value_t = 1)]
    pub image_page: usize,
    /// Remove a push button's picture: its caption shows again.
    #[arg(long)]
    pub clear_image: bool,
}

fn bool_flag(s: &str, what: &str) -> Result<bool, Fail> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        _ => Err(Fail::usage(format!("{what} takes true or false"))),
    }
}

fn edit(a: &EditArgs, g: &Global) -> Result<(), Fail> {
    if a.rename.is_none()
        && a.label.is_none()
        && a.rect.is_none()
        && a.read_only.is_none()
        && a.required.is_none()
        && a.options.is_empty()
        && a.max_len.is_none()
        && a.font_size.is_none()
        && a.bg.is_none()
        && a.border.is_none()
        && a.color.is_none()
        && a.border_width.is_none()
        && a.align.is_none()
        && a.image.is_none()
        && !a.clear_image
        && a.hidden.is_none()
        && a.no_export.is_none()
        && a.action_script.is_none()
        && a.validate_script.is_none()
        && a.calculate_script.is_none()
        && a.format_script.is_none()
        && a.keystroke_script.is_none()
    {
        return Err(Fail::usage("nothing to change: give --rename, --label, --box, --read-only, --required, --hidden, --no-export, --options, --max-len, a look setting, a script flag, --image or --clear-image"));
    }
    if a.image.is_some() && a.clear_image {
        return Err(Fail::usage("--image and --clear-image can't be used together"));
    }
    let image = match (&a.image, a.clear_image) {
        (Some(p), false) => Some(Some(button_image(p, a.image_page, "--image")?)),
        (None, true) => Some(None),
        _ => None,
    };
    let rect = a.rect.as_deref().map(box_of).transpose()?;
    let read_only = a.read_only.as_deref().map(|s| bool_flag(s, "--read-only")).transpose()?;
    let required = a.required.as_deref().map(|s| bool_flag(s, "--required")).transpose()?;
    let hidden = a.hidden.as_deref().map(|s| bool_flag(s, "--hidden")).transpose()?;
    let no_export = a.no_export.as_deref().map(|s| bool_flag(s, "--no-export")).transpose()?;
    let options = (!a.options.is_empty()).then(|| {
        a.options
            .iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| ChoiceOption { export: s.to_string(), display: Some(s.to_string()) })
            .collect::<Vec<_>>()
    });
    let mut look = LookPatch::default();
    let mut look_set = false;
    if let Some(c) = &a.bg {
        look.background = Some(colour(c)?);
        look_set = true;
    }
    if let Some(c) = &a.border {
        look.border_color = Some(colour(c)?);
        look_set = true;
    }
    if let Some(c) = &a.color {
        look.text_color = Some(colour(c)?.ok_or_else(|| Fail::usage("--color can't be none"))?);
        look_set = true;
    }
    if let Some(s) = a.font_size {
        look.font_size = Some(s);
        look_set = true;
    }
    if let Some(w) = a.border_width {
        look.border_width = Some(w);
        look_set = true;
    }
    if let Some(al) = a.align {
        look.align = Some(al.value());
        look_set = true;
    }
    let patch = FieldPatch {
        rename: a.rename.clone(),
        label: a.label.clone(),
        rect,
        read_only,
        required,
        hidden,
        no_export,
        options,
        max_len: a.max_len,
        look: look_set.then_some(look),
        image,
    };
    edit_each("form", &a.files, g, |_, doc| {
        doc.apply(Op::EditField { name: a.name.clone(), patch: patch.clone() }).map_err(Fail::from)?;
        let name = patch.rename.clone().unwrap_or_else(|| a.name.clone());
        apply_scripts(doc, &name, &a.action_script, &a.validate_script, &a.calculate_script, &a.format_script, &a.keystroke_script)?;
        Ok((Default::default(), json!({"edited": 1, "name": name}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct DeleteArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The field to remove (repeat).
    #[arg(long, required = true, action = clap::ArgAction::Append)]
    pub name: Vec<String>,
}

fn delete(a: &DeleteArgs, g: &Global) -> Result<(), Fail> {
    edit_each("form", &a.files, g, |_, doc| {
        let names = a.name.clone();
        let removed = match doc.apply(Op::DeleteFields { names: names.clone() }).map_err(Fail::from)? {
            reader_ops::edit::OpResult::Count(n) => n,
            _ => names.len(),
        };
        Ok((Default::default(), json!({"deleted": removed, "fields": names}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct FlattenArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages whose fields are flattened (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Also flatten annotations into the page content.
    #[arg(long)]
    pub annotations: bool,
}

fn flatten(a: &FlattenArgs, g: &Global) -> Result<(), Fail> {
    edit_each("form", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        let op = if a.annotations {
            Op::Flatten { forms: true, annotations: true, pages: Some(pages.clone()) }
        } else {
            Op::FlattenForm { pages: Some(pages.clone()) }
        };
        let n = match doc.apply(op).map_err(Fail::from)? {
            reader_ops::edit::OpResult::Count(n) => n,
            _ => 0,
        };
        Ok((Default::default(), json!({"flattened": n, "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>()}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct AddWidgetArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The field it shows.
    #[arg(long)]
    pub name: String,
    /// The page the new widget is on (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// Its box, page points from the displayed top-left: x,y,w,h.
    #[arg(long = "box", value_name = "X,Y,W,H", required = true, allow_hyphen_values = true)]
    pub rect: String,
    /// Its text colour: #rrggbb, r,g,b (0..1), or a colour name.
    #[arg(long)]
    pub color: Option<String>,
    /// Its background colour, or `none`.
    #[arg(long)]
    pub bg: Option<String>,
    /// Its border colour, or `none`.
    #[arg(long)]
    pub border: Option<String>,
    /// Its border width in points.
    #[arg(long)]
    pub border_width: Option<f64>,
    /// Its text size in points (0 fits the text to the box).
    #[arg(long)]
    pub font_size: Option<f64>,
    /// Hide it, or show it, whatever the field's other widgets do (/F hidden bit).
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
    pub hidden: Option<bool>,
}

fn widget_look(a: &AddWidgetArgs) -> Result<Option<LookPatch>, Fail> {
    let mut l = LookPatch::default();
    let mut set = false;
    if let Some(c) = &a.color {
        l.text_color = Some(colour(c)?.ok_or_else(|| Fail::usage("--color can't be none"))?);
        set = true;
    }
    if let Some(c) = &a.bg {
        l.background = Some(colour(c)?);
        set = true;
    }
    if let Some(c) = &a.border {
        l.border_color = Some(colour(c)?);
        set = true;
    }
    if let Some(w) = a.border_width {
        l.border_width = Some(w);
        set = true;
    }
    if let Some(s) = a.font_size {
        l.font_size = Some(s);
        set = true;
    }
    Ok(set.then_some(l))
}

fn add_widget(a: &AddWidgetArgs, g: &Global) -> Result<(), Fail> {
    if a.page == 0 {
        return Err(Fail::usage("pages are 1-based"));
    }
    let rect = box_of(&a.rect)?;
    let look = widget_look(a)?;
    let new_ref = std::cell::Cell::new(None);
    edit_each_saved(
        "form add-widget",
        &a.files,
        g,
        |_, doc| {
            let page = a.page - 1;
            let r = match doc.apply(Op::AddFieldWidget { name: a.name.clone(), page, rect, look: look.clone(), hidden: a.hidden }).map_err(Fail::from)? {
                reader_ops::edit::OpResult::Annot(r) => r,
                _ => return Err(Fail::usage("not a widget")),
            };
            new_ref.set(Some(r));
            Ok((Default::default(), json!({"added": 1, "name": a.name, "page": a.page}), vec![]))
        },
        |saved, details| {
            if let Some(r) = new_ref.take() {
                let (num, gn) = saved.saved_ref(r);
                details["widget"] = json!(format!("{num} {gn}"));
            }
        },
    )
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum TabOrderArg {
    Row,
    Column,
    Structure,
}

impl TabOrderArg {
    fn order(self) -> TabOrder {
        match self {
            TabOrderArg::Row => TabOrder::Row,
            TabOrderArg::Column => TabOrder::Column,
            TabOrderArg::Structure => TabOrder::Structure,
        }
    }
}

#[derive(Args, Debug)]
pub struct TabOrderArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The pages (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// row, column, or structure (the page's content order).
    #[arg(long, value_enum)]
    pub order: TabOrderArg,
}

fn tab_order(a: &TabOrderArgs, g: &Global) -> Result<(), Fail> {
    edit_each("form tab-order", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        let n = pages.len();
        doc.apply(Op::SetTabOrder { pages: pages.clone(), order: a.order.order() }).map_err(Fail::from)?;
        Ok((Default::default(), json!({"pages": n, "order": format!("{:?}", a.order).to_lowercase()}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct StripScriptsArgs {
    #[command(flatten)]
    pub files: EditFiles,
}

fn strip_scripts(a: &StripScriptsArgs, g: &Global) -> Result<(), Fail> {
    edit_each("form strip-scripts", &a.files, g, |_, doc| {
        let removed = reader_ops::action::document_actions(doc).scripts.len();
        doc.apply(Op::StripScripts).map_err(Fail::from)?;
        Ok((SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }, json!({"scripts_removed": removed}), vec![]))
    })
}
