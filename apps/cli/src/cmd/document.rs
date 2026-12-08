//! Commands for a document's structure: layers (optional content groups), embedded files, named
//! destinations, page labels, and how the document opens. Every point and box is page space
//! (points from the displayed top-left) and every page number on the command line is 1-based.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each};
use crate::out::Fail;
use clap::{Args, Subcommand};
use reader_ops::edit::attachments::{self, AttachmentSpec};
use reader_ops::edit::catalog::{self, DestFit, LabelStyle, NamedDest, OpenAction, PageLabelRange, ViewerSettings};
use reader_ops::edit::layers::{self, LayerPatch, LayerSpec};
use reader_ops::edit::{EditDoc, SaveOptions};
use std::sync::Arc;

fn page_0(page: usize, doc: &EditDoc) -> Result<usize, Fail> {
    page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {page} is not in the document ({} pages)", doc.page_count())))
}

/// `on` or `off`.
fn on_off(value: &str, flag: &str) -> Result<bool, Fail> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        other => Err(Fail::usage(format!("{flag} `{other}` is on or off"))),
    }
}

/// `on`, `off`, or `clear` (no state: the viewer decides).
fn on_off_clear(value: &str, flag: &str) -> Result<Option<bool>, Fail> {
    if value.trim().eq_ignore_ascii_case("clear") {
        return Ok(None);
    }
    on_off(value, flag).map(Some)
}

fn obj_id(id: reader_ops::pdf::Ref) -> String {
    format!("{} {}", id.num, id.gn)
}

// ---- layer ----

#[derive(Args, Debug)]
pub struct LayerArgs {
    #[command(subcommand)]
    pub action: LayerAction,
}

#[derive(Subcommand, Debug)]
pub enum LayerAction {
    /// Add a layer.
    Add(LayerAddArgs),
    /// Change a layer.
    Edit(LayerEditArgs),
    /// Remove a layer.
    Delete(LayerDeleteArgs),
    /// Put everything a page draws in a layer.
    Assign(LayerAssignArgs),
}

#[derive(Args, Debug)]
pub struct LayerAddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Its name, as a viewer lists it.
    #[arg(long)]
    pub name: String,
    /// Start hidden.
    #[arg(long)]
    pub hidden: bool,
    /// The user can't turn it off.
    #[arg(long)]
    pub locked: bool,
    /// Shown when printing: `on` or `off` (left out: the viewer decides).
    #[arg(long, value_name = "on|off")]
    pub print: Option<String>,
    /// Shown when exporting: `on` or `off`.
    #[arg(long, value_name = "on|off")]
    pub export: Option<String>,
}

#[derive(Args, Debug)]
pub struct LayerEditArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The layer's id ("12 0") or exact name.
    #[arg(long)]
    pub layer: String,
    /// A new name.
    #[arg(long)]
    pub rename: Option<String>,
    /// Shown in the document.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub visible: Option<bool>,
    /// The user can't turn it off.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub locked: Option<bool>,
    /// Shown when printing: `on`, `off` or `clear`.
    #[arg(long, value_name = "on|off|clear")]
    pub print: Option<String>,
    /// Shown when exporting: `on`, `off` or `clear`.
    #[arg(long, value_name = "on|off|clear")]
    pub export: Option<String>,
}

#[derive(Args, Debug)]
pub struct LayerDeleteArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The layer's id ("12 0") or exact name.
    #[arg(long)]
    pub layer: String,
}

#[derive(Args, Debug)]
pub struct LayerAssignArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The layer's id ("12 0") or exact name.
    #[arg(long)]
    pub layer: String,
}

pub fn layer(a: &LayerArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        LayerAction::Add(x) => edit_each("layer", &x.files, g, |input, doc| {
            let spec = LayerSpec {
                name: x.name.clone(),
                visible: !x.hidden,
                locked: x.locked,
                print: x.print.as_deref().map(|v| on_off(v, "--print")).transpose()?,
                export: x.export.as_deref().map(|v| on_off(v, "--export")).transpose()?,
                ..Default::default()
            };
            let id = layers::add_layer(doc, &spec).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            Ok((SaveOptions::default(), serde_json::json!({"layer": obj_id(id), "name": x.name, "visible": spec.visible, "locked": spec.locked, "print": spec.print, "export": spec.export}), vec![]))
        }),
        LayerAction::Edit(x) => edit_each("layer", &x.files, g, |input, doc| {
            if x.rename.is_none() && x.visible.is_none() && x.locked.is_none() && x.print.is_none() && x.export.is_none() {
                return Err(Fail::usage("nothing to change: give --rename, --visible, --locked, --print or --export"));
            }
            let patch = LayerPatch {
                name: x.rename.clone(),
                visible: x.visible,
                locked: x.locked,
                print: x.print.as_deref().map(|v| on_off_clear(v, "--print")).transpose()?,
                export: x.export.as_deref().map(|v| on_off_clear(v, "--export")).transpose()?,
            };
            let id = layers::find_layer(doc, &x.layer).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            layers::edit_layer(doc, &x.layer, &patch).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            Ok((SaveOptions::default(), serde_json::json!({"layer": obj_id(id), "patch": patch}), vec![]))
        }),
        LayerAction::Delete(x) => edit_each("layer", &x.files, g, |input, doc| {
            let id = layers::find_layer(doc, &x.layer).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            layers::delete_layer(doc, &x.layer).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            Ok((SaveOptions::default(), serde_json::json!({"layer": obj_id(id), "removed": true}), vec![]))
        }),
        LayerAction::Assign(x) => edit_each("layer", &x.files, g, |input, doc| {
            let page = page_0(x.page, doc)?;
            let id = layers::find_layer(doc, &x.layer).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            layers::assign_content_layer(doc, page, id).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            Ok((SaveOptions::default(), serde_json::json!({"page": x.page, "layer": obj_id(id)}), vec![]))
        }),
    }
}

// ---- attach ----

#[derive(Args, Debug)]
pub struct AttachArgs {
    #[command(subcommand)]
    pub action: AttachAction,
}

#[derive(Subcommand, Debug)]
pub enum AttachAction {
    /// Embed a file (in the document's list, or as a paperclip on a page).
    Add(AttachAddArgs),
    /// Remove an embedded file.
    Remove(AttachRemoveArgs),
}

#[derive(Args, Debug)]
pub struct AttachAddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The file to embed.
    #[arg(long = "file", value_name = "PATH")]
    pub file: String,
    /// Its name in the document (default: the file's own).
    #[arg(long)]
    pub name: Option<String>,
    /// Its MIME type (`text/plain`).
    #[arg(long)]
    pub mime: Option<String>,
    /// A description.
    #[arg(long)]
    pub desc: Option<String>,
    /// `Source`, `Data`, `Alternative`, `Supplement` or `Unspecified`.
    #[arg(long)]
    pub relationship: Option<String>,
    /// Attach it to this page (1-based) as a paperclip instead of listing the file.
    #[arg(short, long)]
    pub page: Option<usize>,
    /// Where the paperclip sits on that page: x,y,w,h in points from the top-left.
    #[arg(long, value_name = "X,Y,W,H")]
    pub r#box: Option<String>,
}

#[derive(Args, Debug)]
pub struct AttachRemoveArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The attachment's name (or key); repeat.
    #[arg(long, required = true, value_name = "NAME")]
    pub name: Vec<String>,
}

fn parse_box(s: &str) -> Result<[f64; 4], Fail> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("--box `{s}` is not x,y,w,h")))?;
    match v[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 && x >= 0.0 && y >= 0.0 => Ok([x, y, x + w, y + h]),
        _ => Err(Fail::usage("--box takes x,y,w,h with a positive size")),
    }
}

pub fn attach(a: &AttachArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        AttachAction::Add(x) => {
            if x.r#box.is_some() && x.page.is_none() {
                return Err(Fail::usage("--box places the paperclip on a page: give -p/--page too"));
            }
            let path = x.file.as_str();
            crate::confine::read(path)?;
            let bytes = std::fs::read(path).map_err(|e| Fail::io(format!("{path}: {e}")))?;
            let name = x.name.clone().or_else(|| std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned())).ok_or_else(|| Fail::usage("give --name"))?;
            let rect = x.r#box.as_deref().map(parse_box).transpose()?;
            edit_each("attach", &x.files, g, |input, doc| {
                let page = x.page.map(|p| page_0(p, doc)).transpose()?;
                let spec = AttachmentSpec {
                    name: name.clone(),
                    bytes: Arc::new(bytes.clone()),
                    mime: x.mime.clone(),
                    description: x.desc.clone(),
                    relationship: x.relationship.clone(),
                    page,
                    rect,
                };
                let id = attachments::add_attachment(doc, &spec).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
                Ok((SaveOptions::default(), serde_json::json!({"name": name, "bytes": spec.bytes.len(), "file": obj_id(id), "page": x.page}), vec![]))
            })
        }
        AttachAction::Remove(x) => edit_each("attach", &x.files, g, |input, doc| {
            let mut removed = Vec::new();
            for name in &x.name {
                if attachments::remove_attachment(doc, name).map_err(Fail::from).map_err(|e| e.file(&input.name))? {
                    removed.push(name.clone());
                }
            }
            if removed.is_empty() {
                return Err(Fail::usage(format!("no attachment named {}", x.name.join(", "))).file(&input.name));
            }
            Ok((SaveOptions::default(), serde_json::json!({"removed": removed}), vec![]))
        }),
    }
}

// ---- dest ----

#[derive(Args, Debug)]
pub struct DestArgs {
    #[command(subcommand)]
    pub action: DestAction,
}

#[derive(Subcommand, Debug)]
pub enum DestAction {
    /// Add a named destination.
    Add(DestAddArgs),
    /// Remove named destinations.
    Delete(DestDeleteArgs),
}

#[derive(Args, Debug)]
pub struct DestAddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The destination's name.
    #[arg(long)]
    pub name: String,
    /// The page it goes to (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// `xyz`, `fit`, `fith`, `fitv` or `fitb` (default `fit`).
    #[arg(long, default_value = "fit")]
    pub fit: String,
    /// With xyz or fitv: the page point the view starts at, across.
    #[arg(long)]
    pub left: Option<f64>,
    /// With xyz or fith: the page point the view's top starts at.
    #[arg(long)]
    pub top: Option<f64>,
    /// With xyz: the zoom (1 = 100%).
    #[arg(long)]
    pub zoom: Option<f64>,
}

#[derive(Args, Debug)]
pub struct DestDeleteArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The destination's name; repeat.
    #[arg(long, required = true, value_name = "NAME")]
    pub name: Vec<String>,
}

fn dest_fit(fit: &str, left: Option<f64>, top: Option<f64>, zoom: Option<f64>) -> Result<DestFit, Fail> {
    if zoom.is_some_and(|z| z <= 0.0) {
        return Err(Fail::usage("--zoom is above 0 (1 is 100%)"));
    }
    match fit.trim().to_ascii_lowercase().as_str() {
        "xyz" => Ok(DestFit::Xyz { left, top, zoom }),
        "fit" => Ok(DestFit::Fit),
        "fith" => Ok(DestFit::FitH { top }),
        "fitv" => Ok(DestFit::FitV { left }),
        "fitb" => Ok(DestFit::FitB),
        "fitr" => Err(Fail::usage("fith, fitv and fitb take no rectangle; xyz takes --left, --top and --zoom")),
        other => Err(Fail::usage(format!("--fit `{other}` is xyz, fit, fith, fitv or fitb"))),
    }
}

pub fn dest(a: &DestArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        DestAction::Add(x) => {
            let fit = dest_fit(&x.fit, x.left, x.top, x.zoom)?;
            edit_each("dest", &x.files, g, |input, doc| {
                let page = page_0(x.page, doc)?;
                let dest = NamedDest { name: x.name.clone(), page, fit: fit.clone() };
                catalog::set_dests(doc, std::slice::from_ref(&dest), false).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
                Ok((SaveOptions::default(), serde_json::json!({"name": x.name, "page": x.page, "fit": fit.name()}), vec![]))
            })
        }
        DestAction::Delete(x) => edit_each("dest", &x.files, g, |input, doc| {
            let n = catalog::delete_dests(doc, &x.name).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            if n == 0 {
                return Err(Fail::usage(format!("no destination named {}", x.name.join(", "))).file(&input.name));
            }
            Ok((SaveOptions::default(), serde_json::json!({"removed": n, "names": x.name}), vec![]))
        }),
    }
}

// ---- page-labels ----

#[derive(Args, Debug)]
pub struct PageLabelsArgs {
    #[command(subcommand)]
    pub action: PageLabelsAction,
}

#[derive(Subcommand, Debug)]
pub enum PageLabelsAction {
    /// Set the page labels.
    Set(PageLabelsSetArgs),
    /// Remove them (pages number as 1, 2, 3 again).
    Clear(PageLabelsClearArgs),
}

#[derive(Args, Debug)]
pub struct PageLabelsSetArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// `START:STYLE[:PREFIX[:FIRST]]`, where START is 1-based, STYLE is D, R, r, A, a or none, and
    /// FIRST the number the range starts at (`1:r::1`, `3:D:Ch-:1`); repeat.
    #[arg(long = "range", required = true, value_name = "START:STYLE[:PREFIX[:FIRST]]")]
    pub range: Vec<String>,
}

#[derive(Args, Debug)]
pub struct PageLabelsClearArgs {
    #[command(flatten)]
    pub files: EditFiles,
}

fn parse_range(s: &str) -> Result<PageLabelRange, Fail> {
    let parts: Vec<&str> = s.splitn(4, ':').collect();
    if parts.len() < 2 {
        return Err(Fail::usage(format!("--range `{s}` is START:STYLE[:PREFIX[:FIRST]]")));
    }
    let start: usize = parts[0].trim().parse().map_err(|_| Fail::usage(format!("--range `{s}`: START is a page number")))?;
    if start == 0 {
        return Err(Fail::usage("--range pages are 1-based"));
    }
    let style = LabelStyle::parse(parts[1].trim()).ok_or_else(|| Fail::usage(format!("--range `{s}`: STYLE is D, R, r, A, a or none")))?;
    let prefix = parts.get(2).map(|p| p.to_string()).filter(|p| !p.is_empty());
    let start_num: u32 = match parts.get(3) {
        Some(first) if !first.trim().is_empty() => first.trim().parse().map_err(|_| Fail::usage(format!("--range `{s}`: FIRST is a number")))?,
        _ => 1,
    };
    if start_num == 0 {
        return Err(Fail::usage("--range FIRST starts at 1 or more"));
    }
    Ok(PageLabelRange { start_page: start - 1, style, prefix, start_num })
}

pub fn page_labels(a: &PageLabelsArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        PageLabelsAction::Set(x) => {
            let ranges: Vec<PageLabelRange> = x.range.iter().map(|r| parse_range(r)).collect::<Result<_, _>>()?;
            edit_each("page-labels", &x.files, g, |input, doc| {
                catalog::set_page_labels(doc, &ranges).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
                Ok((SaveOptions::default(), serde_json::json!({"ranges": ranges.len()}), vec![]))
            })
        }
        PageLabelsAction::Clear(x) => edit_each("page-labels", &x.files, g, |input, doc| {
            catalog::set_page_labels(doc, &[]).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
            Ok((SaveOptions::default(), serde_json::json!({"ranges": 0}), vec![]))
        }),
    }
}

// ---- viewer ----

#[derive(Args, Debug)]
pub struct ViewerArgs {
    #[command(subcommand)]
    pub action: ViewerAction,
}

#[derive(Subcommand, Debug)]
pub enum ViewerAction {
    /// Set what opening the document does and how a viewer presents it.
    Set(ViewerSetArgs),
}

#[derive(Args, Debug)]
pub struct ViewerSetArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// `UseNone`, `UseOutlines`, `UseThumbs`, `FullScreen`, `UseOC` or `UseAttachments`.
    #[arg(long)]
    pub page_mode: Option<String>,
    /// `SinglePage`, `OneColumn`, `TwoColumnLeft`, `TwoColumnRight`, `TwoPageLeft` or `TwoPageRight`.
    #[arg(long)]
    pub page_layout: Option<String>,
    /// `l2r` or `r2l`.
    #[arg(long)]
    pub direction: Option<String>,
    /// The mode full screen exits into: `UseNone`, `UseOutlines`, `UseThumbs` or `UseOC`.
    #[arg(long)]
    pub non_full_screen_page_mode: Option<String>,
    /// Open on this page (1-based).
    #[arg(long)]
    pub open_page: Option<usize>,
    /// How that page is shown: `xyz`, `fit`, `fith`, `fitv` or `fitb` (default `fit`).
    #[arg(long)]
    pub open_fit: Option<String>,
    /// With an `xyz` or `fith` open action: where the view's top starts, in page points.
    #[arg(long)]
    pub open_top: Option<f64>,
    /// With an `xyz` open action: the zoom (1 is 100%).
    #[arg(long)]
    pub open_zoom: Option<f64>,
    /// Open at this named destination.
    #[arg(long)]
    pub open_dest: Option<String>,
    /// Open this URI.
    #[arg(long)]
    pub open_uri: Option<String>,
    /// Remove the open action.
    #[arg(long)]
    pub clear_open_action: bool,
    /// Show the document's title rather than its file name in the window.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub display_doc_title: Option<bool>,
    /// Fit the window to the first page.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub fit_window: Option<bool>,
    /// Centre the window on the screen.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub center_window: Option<bool>,
    /// Hide the viewer's tool bar.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub hide_toolbar: Option<bool>,
    /// Hide the viewer's menu bar.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub hide_menubar: Option<bool>,
    /// Hide the viewer's window controls.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub hide_window_ui: Option<bool>,
}

pub fn viewer(a: &ViewerArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        ViewerAction::Set(x) => {
            let settings = ViewerSettings {
                page_mode: x.page_mode.clone(),
                page_layout: x.page_layout.clone(),
                direction: x.direction.as_deref().map(|d| match d.trim().to_ascii_lowercase().as_str() {
                    "l2r" => "L2R".to_string(),
                    "r2l" => "R2L".to_string(),
                    _ => d.to_string(),
                }),
                non_full_screen_page_mode: x.non_full_screen_page_mode.clone(),
                display_doc_title: x.display_doc_title,
                hide_toolbar: x.hide_toolbar,
                hide_menubar: x.hide_menubar,
                hide_window_ui: x.hide_window_ui,
                fit_window: x.fit_window,
                center_window: x.center_window,
            };
            let taking_action = x.clear_open_action || x.open_uri.is_some() || x.open_dest.is_some() || x.open_page.is_some();
            let given = [x.open_uri.is_some(), x.open_dest.is_some(), x.open_page.is_some(), x.clear_open_action].iter().filter(|v| **v).count();
            if given > 1 {
                return Err(Fail::usage("give one of --open-page, --open-dest, --open-uri or --clear-open-action"));
            }
            if given == 0 && (x.open_fit.is_some() || x.open_top.is_some() || x.open_zoom.is_some()) {
                return Err(Fail::usage("--open-fit, --open-top and --open-zoom go with --open-page"));
            }
            if settings.is_empty() && !taking_action {
                return Err(Fail::usage("nothing to set: give a viewer setting, an open action, or --clear-open-action"));
            }
            let action = if x.clear_open_action {
                Some(OpenAction::Clear)
            } else if let Some(uri) = &x.open_uri {
                Some(OpenAction::Uri(uri.clone()))
            } else if let Some(name) = &x.open_dest {
                Some(OpenAction::GoToNamed(name.clone()))
            } else if let Some(page) = x.open_page {
                let fit = dest_fit(x.open_fit.as_deref().unwrap_or("fit"), None, x.open_top, x.open_zoom)?;
                let page = page.checked_sub(1).ok_or_else(|| Fail::usage("--open-page is 1 or more"))?;
                Some(OpenAction::GoTo { page, fit })
            } else {
                None
            };
            edit_each("viewer", &x.files, g, |input, doc| {
                if let Some(action) = &action {
                    if let OpenAction::GoTo { page, .. } = action {
                        page_0(page + 1, doc)?;
                    }
                    catalog::set_open_action(doc, action).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
                }
                if !settings.is_empty() {
                    catalog::set_viewer_settings(doc, &settings).map_err(Fail::from).map_err(|e| e.file(&input.name))?;
                }
                Ok((SaveOptions::default(), serde_json::json!({"settings": settings, "open_action": action.is_some()}), vec![]))
            })
        }
    }
}
