//! `plugin`: run one plugin package once on one Event, with only the capabilities granted on
//! the command line. The host is `reader_plugins::Instance`; the VM and renderer are its own.
//!
//! A package may be a bundled name, a self-contained plugin.toml (or `-` on stdin), or a
//! directory holding plugin.toml, main.js, shade.wgsl and any assets the manifest names. A PDF
//! with `--pdf FILE` (or a trailing FILE argument) supplies the bounded page context; proposals
//! are previewed in the result and are written only with `--apply OUT.pdf` (or `--apply` with
//! `--output` when the plugin has no texture or text output).

use crate::Global;
use crate::input::Input;
use crate::out::{Fail, line, print_json, schema};
use crate::secret::PasswordArgs;
use crate::write::{WriteOpts, Written};
use clap::Args;
use reader_plugins::{Capability, Control, Edit, Effects, Event, Fault, Frame, Instance, Package, Snapshot, Texture};
use schemars::JsonSchema;
use serde::Serialize;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A valid Event is bounded by the protocol; this bounds the JSON read before parsing.
const MAX_EVENT_BYTES: usize = 256 * 1024;

#[derive(Args, Debug)]
pub struct PluginArgs {
    /// A plugin package TOML file (`-` reads it from stdin), a package directory, or a bundled plugin id.
    pub package: String,
    /// A PDF to supply the bounded context of the current page, as a trailing path (same as --pdf).
    #[arg(value_name = "FILE")]
    pub file: Option<String>,
    /// A PDF to supply the bounded context of the current page.
    #[arg(long, value_name = "FILE", conflicts_with = "file")]
    pub pdf: Option<String>,
    /// The 1-based page of the PDF for the context and proposal (default 1).
    #[arg(short, long, value_name = "N", conflicts_with = "anchor")]
    pub page: Option<usize>,
    /// Resolve the PDF page from an anchor the plugin returned instead of naming --page.
    #[arg(long, value_name = "ANCHOR")]
    pub anchor: Option<String>,
    /// The document revision carried in the bounded context (default 0).
    #[arg(long, value_name = "N")]
    pub revision: Option<u64>,
    #[command(flatten)]
    pub password: PasswordArgs,
    /// Read the script from this file instead of the package's `source` (`-` reads it from stdin; needs a plugin.toml package).
    #[arg(long, value_name = "PATH")]
    pub source: Option<String>,
    /// Read the WGSL shader from this file instead of the package's `shader` (`-` reads it from stdin; needs --source).
    #[arg(long, value_name = "PATH")]
    pub shader: Option<String>,
    /// The Event as JSON text (`-` reads it from stdin).
    #[arg(long, value_name = "JSON", conflicts_with = "event_file")]
    pub event: Option<String>,
    /// The Event JSON in this file (`-` reads it from stdin).
    #[arg(long, value_name = "PATH", conflicts_with = "event")]
    pub event_file: Option<String>,
    /// Explicitly grant a capability the plugin asks for; repeat for each. Without it the plugin is denied.
    #[arg(long = "grant", value_name = "CAPABILITY")]
    pub grants: Vec<String>,
    /// Write the canvas texture as a PNG, or the text output when there is no texture, here.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    /// Apply the plugin's document proposal to the PDF and write it here. With no path, `--output` names the PDF.
    #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = "")]
    pub apply: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[schemars(inline)]
struct ContributesDoc {
    commands: Vec<String>,
    tools: Vec<String>,
    panels: Vec<String>,
    signature_styles: Vec<String>,
    selection_actions: Vec<String>,
    export_actions: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct TextureDoc {
    width: u32,
    height: u32,
    png_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

/// `reader.plugin/1`
#[derive(Serialize, JsonSchema)]
pub struct PluginDoc {
    schema: String,
    id: String,
    name: String,
    version: String,
    api_version: u32,
    entry: String,
    capabilities: Vec<String>,
    contributes: ContributesDoc,
    grants: Vec<String>,
    #[schemars(with = "Vec<serde_json::Value>")]
    controls: Vec<Control>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    edit: Option<Edit>,
    #[schemars(with = "serde_json::Value")]
    effects: Effects,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    context: Option<serde_json::Value>,
    #[schemars(with = "serde_json::Value")]
    storage: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    applied: Option<Written>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    texture: Option<TextureDoc>,
}

fn fault(f: Fault) -> Fail {
    match f {
        Fault::Package => Fail::new("plugin_package", 2, "the plugin package is invalid"),
        Fault::Denied => Fail::new(
            "plugin_denied",
            6,
            "the plugin asked for a capability that was not granted",
        )
        .hint("pass --grant CAPABILITY for each capability the package asks for"),
        Fault::Limit => Fail::new("plugin_limit", 6, "the plugin hit a resource limit"),
        Fault::Script => Fail::new("plugin_script", 6, "the plugin script failed"),
        Fault::Shader => Fail::new("plugin_shader", 6, "the plugin shader was rejected"),
        Fault::Protocol => Fail::new("plugin_protocol", 6, "the plugin returned an invalid result"),
        Fault::Unavailable => Fail::new("plugin_unavailable", 6, "the plugin engine is unavailable"),
    }
}

fn capability(code: &str) -> Result<Capability, Fail> {
    serde_json::from_value::<Capability>(serde_json::Value::String(code.to_owned())).map_err(|_| {
        Fail::usage(format!(
            "--grant {code}: give a capability code the package asks for (document.read, document.edit, annotations.read, outline.read, page.text, links.resolve, page.preview, export.text, output.text, export.image, metadata.propose, ocr.request, canvas.shader, page.shader, pdf.query, page.overlay, vector.recipe, table.compute, storage.local, ui.surface or gpu.offscreen)"
        ))
    })
}

fn read_bounded(mut r: impl Read, max: usize, what: &str) -> Result<Vec<u8>, Fail> {
    let mut bytes = Vec::new();
    r.by_ref()
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Fail::io(format!("{what}: {e}")))?;
    if bytes.len() > max {
        return Err(Fail::new("plugin_limit", 6, format!("{what}: over {max} bytes")));
    }
    Ok(bytes)
}

fn check_regular(meta: &std::fs::Metadata, path: &str, max: usize) -> Result<(), Fail> {
    if !meta.is_file() {
        return Err(Fail::usage(format!("{path}: not a regular file")));
    }
    if meta.len() > max as u64 {
        return Err(Fail::new("plugin_limit", 6, format!("{path}: over {max} bytes")));
    }
    Ok(())
}

#[cfg(unix)]
fn open_nonblocking(path: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_nonblocking(path: &str) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

fn file_err(path: &str, e: std::io::Error) -> Fail {
    Fail::io(format!("{path}: {e}")).file(path)
}

fn read_file(path: &str, max: usize) -> Result<Vec<u8>, Fail> {
    crate::confine::read(path)?;
    check_regular(&std::fs::metadata(path).map_err(|e| file_err(path, e))?, path, max)?;
    let f = open_nonblocking(path).map_err(|e| file_err(path, e))?;
    check_regular(&f.metadata().map_err(|e| file_err(path, e))?, path, max)?;
    read_bounded(f, max, path)
}

fn read_stdin(max: usize) -> Result<Vec<u8>, Fail> {
    crate::confine::read("-")?;
    read_bounded(std::io::stdin().lock(), max, "stdin")
}

fn read_input(path: &str, max: usize) -> Result<Vec<u8>, Fail> {
    if path == "-" {
        read_stdin(max)
    } else {
        read_file(path, max)
    }
}

fn read_text(path: &str, max: usize) -> Result<String, Fail> {
    let bytes = read_input(path, max)?;
    let from = if path == "-" { "stdin" } else { path };
    String::from_utf8(bytes).map_err(|_| Fail::new("plugin_package", 2, format!("{from}: not UTF-8")).file(from))
}

fn from_name(path: &str) -> &str {
    if path == "-" { "stdin" } else { path }
}

/// Parse one package file (or stdin) or load a package directory (plugin.toml, main.js,
/// shade.wgsl and assets, with no symlinks). A file package with --source reads only the
/// explicitly named script and shader; nothing beside plugin.toml is discovered.
fn load_package(a: &PluginArgs) -> Result<Package, Fail> {
    let from = from_name(&a.package);
    if a.package != "-" && Path::new(&a.package).is_dir() {
        crate::confine::read(&a.package)?;
        let mut package = Package::from_dir(Path::new(&a.package)).map_err(|f| fault(f).file(from))?;
        if let Some(source_path) = &a.source {
            package.source = read_text(source_path, reader_plugins::MAX_SOURCE_BYTES)?;
            if let Some(shader_path) = &a.shader {
                package.shader = Some(read_text(shader_path, reader_plugins::MAX_SHADER_BYTES)?);
            }
            package.validate().map_err(|f| fault(f).file(from))?;
        }
        return Ok(package);
    }
    let manifest_bytes = read_input(&a.package, reader_plugins::MAX_PACKAGE_BYTES)?;
    let Some(source_path) = &a.source else {
        return Package::parse(&manifest_bytes).map_err(|f| fault(f).file(from));
    };
    let manifest = std::str::from_utf8(&manifest_bytes)
        .map_err(|_| Fail::new("plugin_package", 2, format!("{from}: not UTF-8")).file(from))?;
    let source = read_text(source_path, reader_plugins::MAX_SOURCE_BYTES)?;
    let shader = match &a.shader {
        Some(path) => Some(read_text(path, reader_plugins::MAX_SHADER_BYTES)?),
        None => None,
    };
    Package::new(manifest, &source, shader.as_deref()).map_err(|f| fault(f).file(from))
}

fn read_json<T: serde::de::DeserializeOwned>(bytes: &[u8], from: &str, what: &str) -> Result<T, Fail> {
    let text = std::str::from_utf8(bytes).map_err(|_| Fail::usage(format!("{from}: not UTF-8")))?;
    serde_json::from_str(text).map_err(|e| Fail::usage(format!("{from}: not a valid {what}: {e}")))
}

fn bundled(name: &str) -> Option<Package> {
    reader_plugins::bundled().into_iter().find(|p| p.manifest.id == name)
}

fn read_event(a: &PluginArgs) -> Result<Event, Fail> {
    match (&a.event, &a.event_file) {
        (Some(s), _) if s == "-" => read_json(&read_stdin(MAX_EVENT_BYTES)?, "stdin", "Event"),
        (Some(s), _) => {
            if s.len() > MAX_EVENT_BYTES {
                return Err(Fail::usage(format!("--event: over {MAX_EVENT_BYTES} bytes")));
            }
            read_json(s.as_bytes(), "--event", "Event")
        }
        (_, Some(path)) if path == "-" => read_json(&read_stdin(MAX_EVENT_BYTES)?, "stdin", "Event"),
        (_, Some(path)) => read_json(&read_file(path, MAX_EVENT_BYTES)?, path, "Event"),
        _ => Err(Fail::usage("give the Event with --event JSON or --event-file PATH")),
    }
}

fn wait(instance: &mut Instance) -> Result<Frame, Fail> {
    loop {
        if let Some(r) = instance.poll() {
            return r.map_err(fault);
        }
        if !instance.busy() {
            return Err(fault(Fault::Unavailable));
        }
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

fn control_line(c: &Control) -> String {
    match c {
        Control::Label { text } => format!("label    {text}"),
        Control::Slider {
            id,
            label,
            min,
            max,
            value,
        } => format!("slider   {id} {label}: {value} ({min}..{max})"),
        Control::Toggle { id, label, value } => format!("toggle   {id} {label}: {value}"),
        Control::Swatches {
            id,
            label,
            colors,
            value,
        } => {
            format!("swatches {id} {label}: {value:#08x} of {} colours", colors.len())
        }
        Control::Button { id, label } => format!("button   {id} {label}"),
    }
}

fn texture_doc(t: &Texture, path: Option<&str>) -> TextureDoc {
    TextureDoc {
        width: t.width,
        height: t.height,
        png_bytes: t.png.len(),
        path: path.map(str::to_string),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (Path::new(a).canonicalize(), Path::new(b).canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}

fn snapshot_title(name: &str) -> String {
    if name == "-" {
        return "stdin".to_string();
    }
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document");
    let mut title = String::new();
    for c in base.chars() {
        if c.is_control()
            || matches!(
                c as u32,
                0x061C | 0x180E | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF
            )
        {
            continue;
        }
        if title.len() + c.len_utf8() > reader_plugins::MAX_TITLE_BYTES {
            break;
        }
        title.push(c);
    }
    title
}

fn effects_line(e: &Effects, applied: bool) -> Option<String> {
    let mut parts = Vec::new();
    for edit in &e.edits {
        let kind = edit.get("kind").and_then(serde_json::Value::as_str).unwrap_or("edit");
        parts.push(format!("edit {kind}"));
    }
    for overlay in &e.overlays {
        let kind = overlay
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("overlay");
        parts.push(format!("overlay {kind}"));
    }
    if e.vector.is_some() {
        parts.push("vector".to_string());
    }
    if e.metadata.is_some() {
        parts.push("metadata".to_string());
    }
    if let Some(navigate) = &e.navigate {
        parts.push(format!("navigate {navigate}"));
    }
    if e.image {
        parts.push("image".to_string());
    }
    if e.ocr {
        parts.push("ocr".to_string());
    }
    if let Some(lens) = e.lens {
        parts.push(format!("lens {lens}"));
    }
    if parts.is_empty() {
        return None;
    }
    if !applied && (!e.edits.is_empty() || e.vector.is_some() || e.metadata.is_some()) {
        parts.push("preview only; pass --apply OUT.pdf to write".to_string());
    }
    Some(format!("proposal: {}", parts.join(", ")))
}

struct PdfState {
    input: Arc<Input>,
    page: usize,
}

fn apply_proposal(
    input: &Input,
    page: usize,
    effects: &Effects,
    target: &str,
    password: Option<&str>,
) -> Result<Written, Fail> {
    if effects.edits.is_empty() && effects.vector.is_none() && effects.metadata.is_none() {
        return Err(Fail::new("no_proposal", 6, "the plugin proposed no document changes")
            .hint("run a plugin that returns effects.edits, vector or metadata"));
    }
    let current = input.doc()?;
    let op = reader_ops::edit::plugin::apply(
        current,
        page,
        &effects.edits,
        effects.vector.as_ref(),
        effects.metadata.as_ref(),
    )
    .map_err(|e| {
        Fail::new("plugin_proposal", 6, format!("the plugin proposal was rejected: {e}"))
            .hint("give an existing page whose geometry matches the proposal")
    })?;
    let mut doc = crate::cmd::edit::open(input, password)?;
    doc.apply(op).map_err(Fail::from)?;
    let mut options = reader_ops::edit::SaveOptions::default();
    if doc.source_count() > 0 {
        options.encrypt = reader_ops::pdf::crypt::kept(doc.source(0)).map_err(Fail::from)?;
    }
    let write = WriteOpts {
        output: Some(target.to_string()),
        ..Default::default()
    };
    let (written, _) = crate::cmd::edit::save_doc_report(&doc, target, false, &write, options, doc.page_count())?;
    Ok(written)
}

pub fn run(a: &PluginArgs, g: &Global) -> Result<(), Fail> {
    let pdf_name = a.pdf.as_deref().or(a.file.as_deref());
    let stdin_uses = [
        a.package == "-",
        a.event.as_deref() == Some("-"),
        a.event_file.as_deref() == Some("-"),
        a.source.as_deref() == Some("-"),
        a.shader.as_deref() == Some("-"),
        pdf_name == Some("-"),
    ]
    .into_iter()
    .filter(|used| *used)
    .count();
    if stdin_uses > 1 {
        return Err(Fail::usage("only one input may read standard input"));
    }
    let builtin = bundled(&a.package);
    if builtin.is_some() && (a.source.is_some() || a.shader.is_some()) {
        return Err(Fail::usage("--source and --shader need a plugin.toml package"));
    }
    if a.shader.is_some() && a.source.is_none() {
        return Err(Fail::usage("--shader needs --source"));
    }
    if pdf_name.is_none() {
        if a.page.is_some() {
            return Err(Fail::usage("--page needs a PDF: give FILE.pdf or --pdf FILE"));
        }
        if a.anchor.is_some() {
            return Err(Fail::usage("--anchor needs a PDF: give FILE.pdf or --pdf FILE"));
        }
        if a.revision.is_some() {
            return Err(Fail::usage("--revision needs a PDF: give FILE.pdf or --pdf FILE"));
        }
    }
    let package_input = (builtin.is_none() && a.package != "-").then_some(a.package.as_str());
    let package = match builtin {
        Some(package) => package,
        None => load_package(a)?,
    };
    let mut event = read_event(a)?;
    let mut grants = Vec::new();
    for code in &a.grants {
        let c = capability(code)?;
        if grants.contains(&c) {
            return Err(Fail::usage(format!("--grant {code} given more than once")));
        }
        grants.push(c);
    }
    // Validate grants before opening the PDF, prompting for a password or sampling a page.
    reader_plugins::authorize(&package, &grants).map_err(fault)?;
    let apply_from_output = a.apply.as_deref() == Some("");
    let apply_target = match a.apply.as_deref() {
        None => None,
        Some("") => match a.output.as_deref() {
            Some(out) if out != "-" && !out.is_empty() => Some(out.to_string()),
            _ => {
                return Err(Fail::usage(
                    "--apply needs a path: --apply OUT.pdf (or --output OUT.pdf with --apply)",
                ));
            }
        },
        Some(path) => {
            if path == "-" {
                return Err(Fail::usage("give a file path: the report is JSON on stdout"));
            }
            Some(path.to_string())
        }
    };
    let mut inputs: Vec<String> = Vec::new();
    if let Some(p) = package_input {
        inputs.push(p.to_string());
    }
    for p in [a.event_file.as_deref(), a.source.as_deref(), a.shader.as_deref()]
        .into_iter()
        .flatten()
    {
        if p != "-" {
            inputs.push(p.to_string());
        }
    }
    if let Some(p) = pdf_name
        && p != "-"
    {
        inputs.push(p.to_string());
    }
    if let Some(out) = &a.output {
        if out == "-" {
            return Err(Fail::usage("give a file path: the result is JSON on stdout"));
        }
        crate::write::check_not_input(out, &inputs)?;
    }
    if let Some(target) = &apply_target {
        if pdf_name.is_none() {
            return Err(Fail::usage("--apply needs a PDF: give FILE.pdf or --pdf FILE"));
        }
        crate::write::check_not_input(target, &inputs)?;
        if let Some(out) = &a.output
            && !apply_from_output
            && same_path(out, target)
        {
            return Err(Fail::usage("--output and --apply must name different files"));
        }
    }
    let manifest = &package.manifest;
    let info = (
        manifest.id.clone(),
        manifest.name.clone(),
        manifest.version.clone(),
        manifest.api_version,
    );
    let entry = manifest.entry.clone();
    let capabilities: Vec<String> = manifest.capabilities.iter().map(|c| c.code().to_owned()).collect();
    let contributes = ContributesDoc {
        commands: manifest.contributes.commands.clone(),
        tools: manifest.contributes.tools.clone(),
        panels: manifest.contributes.panels.clone(),
        signature_styles: manifest.contributes.signature_styles.clone(),
        selection_actions: manifest.contributes.selection_actions.clone(),
        export_actions: manifest.contributes.export_actions.clone(),
    };
    let has_read = manifest.has(Capability::DocumentRead)
        || manifest.capabilities.iter().any(|c| {
            matches!(
                c.code(),
                "annotations.read"
                    | "outline.read"
                    | "page.text"
                    | "links.resolve"
                    | "page.preview"
                    | "pdf.query"
                    | "table.compute"
            )
        });
    let mut pdf_state = None;
    let mut context_out = None;
    if let Some(name) = pdf_name {
        let password = a.password.get()?;
        let input = Input::open(name, password)?;
        let doc = input.doc()?;
        let revision = a.revision.unwrap_or(0);
        let page = if let Some(anchor) = &a.anchor {
            reader_ops::plugin::resolve(doc, revision, anchor)
                .ok_or_else(|| Fail::usage(format!("--anchor {anchor}: no page matches")))?
        } else {
            let page = a.page.unwrap_or(1);
            page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| {
                Fail::usage(format!(
                    "page {page} is not in the document ({} pages)",
                    doc.page_count()
                ))
            })?
        };
        let size = doc.page_size(page).map_err(|e| Fail::from(e).file(name))?;
        if has_read {
            let cap_codes: Vec<String> = manifest.capabilities.iter().map(|c| c.code().to_owned()).collect();
            let cap_refs: Vec<&str> = cap_codes.iter().map(String::as_str).collect();
            let context = reader_ops::plugin::context(doc, page, revision, &cap_refs);
            event.context = context.clone();
            context_out = Some(context);
        }
        if manifest.has(Capability::DocumentRead) {
            event.document = Some(Snapshot {
                pages: doc.page_count(),
                page: page + 1,
                width: size.w,
                height: size.h,
                title: snapshot_title(name),
                selection: String::new(),
            });
        }
        pdf_state = Some(PdfState { input, page });
    }
    let save_ink = (a.output.is_some() && !apply_from_output && reader_plugins::handwriting_tables(&package).is_some())
        .then(|| (package.clone(), event.clone()));
    let mut instance = Instance::start(package, &grants).map_err(fault)?;
    instance.submit(event).map_err(fault)?;
    let mut frame = wait(&mut instance)?;
    if let Some((package, event)) = save_ink
        && frame.edit == Some(Edit::Signature)
    {
        frame.texture = Some(handwriting(&package, &event)?);
    }
    let storage = instance.storage().clone();
    let frame_has_output = frame.texture.is_some() || frame.output.is_some();
    if apply_from_output && frame_has_output {
        return Err(Fail::usage(
            "--apply without a path uses --output for the PDF; give --apply OUT.pdf and --output for the plugin's output",
        ));
    }
    if a.output.is_some() && !apply_from_output && !frame_has_output {
        return Err(Fail::new(
            "no_texture",
            6,
            "the plugin returned neither a canvas texture nor text output",
        )
        .hint("write output only for an action that draws with the canvas capability or returns output text"));
    }
    let applied = if let Some(target) = &apply_target {
        let state = pdf_state
            .as_ref()
            .ok_or_else(|| Fail::usage("--apply needs a PDF: give FILE.pdf or --pdf FILE"))?;
        let password = a.password.get()?;
        Some(apply_proposal(
            &state.input,
            state.page,
            &frame.effects,
            target,
            password,
        )?)
    } else {
        None
    };
    let (path, text_path) = if apply_from_output {
        (None, None)
    } else if let Some(out) = &a.output {
        if let Some(tex) = frame.texture.as_ref() {
            crate::write::write_file(out, &tex.png)?;
            (Some(out.as_str()), None)
        } else if let Some(text) = frame.output.as_ref() {
            crate::write::write_file(out, text.as_bytes())?;
            (None, Some(out.as_str()))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    if g.json {
        return print_json(&PluginDoc {
            schema: schema("plugin"),
            id: info.0,
            name: info.1,
            version: info.2,
            api_version: info.3,
            entry,
            capabilities,
            contributes,
            grants: a.grants.clone(),
            controls: frame.controls,
            edit: frame.edit,
            effects: frame.effects,
            context: context_out,
            storage,
            applied,
            output: frame.output,
            texture: frame.texture.as_ref().map(|t| texture_doc(t, path)),
        });
    }
    line(format!("plugin: {} {} ({})", info.1, info.2, info.0))?;
    for c in &frame.controls {
        line(control_line(c))?;
    }
    if let Some(e) = &frame.edit {
        match e {
            Edit::Signature => line("edit: signature")?,
        }
    }
    if let Some(proposal) = effects_line(&frame.effects, applied.is_some()) {
        line(proposal)?;
    }
    for (k, v) in &storage {
        line(format!("storage: {k} = {v}"))?;
    }
    if let Some(w) = &applied {
        line(format!(
            "applied: wrote {} ({} pages, {} bytes)",
            w.path, w.pages, w.bytes
        ))?;
    }
    if let Some(o) = &frame.output {
        line(format!("output: {o}"))?;
        if let Some(p) = text_path {
            line(format!("text: wrote {p} ({} bytes)", o.len()))?;
        }
    }
    if let Some(t) = frame.texture.as_ref() {
        match path {
            Some(p) => line(format!(
                "texture: {}x{}, wrote {p} ({} bytes)",
                t.width,
                t.height,
                t.png.len()
            ))?,
            None => line(format!(
                "texture: {}x{} ({} PNG bytes; pass -o PATH to save)",
                t.width,
                t.height,
                t.png.len()
            ))?,
        }
    }
    Ok(())
}

// The headless equivalent of the pad's Save gesture. The reducer has already approved
// this generation. Consume its declared tables and render exactly the settled take.
fn handwriting(package: &Package, event: &Event) -> Result<Texture, Fail> {
    use reader_ink::{Material, Style};
    use reader_ops::edit::sign;
    let tables = reader_plugins::handwriting_tables(package).ok_or_else(|| fault(Fault::Package))?;
    let option = |key: &str, default: usize, max: usize| {
        let value = event.values.get(key).copied().unwrap_or(default as f64);
        if value.fract() != 0. || value < 0. || value >= max as f64 {
            return Err(Fail::usage(format!("invalid {key} index")));
        }
        Ok(value as usize)
    };
    let material = Material::ALL[option("material", 2, 4)?];
    let hand = Style::ALL[option("hand", 0, 5)?];
    let drawing = if event.text.trim().is_empty() {
        let strokes: Vec<Vec<_>> = event
            .strokes
            .iter()
            .map(|stroke| stroke.iter().map(|[x, y]| [x * 448., y * 160.]).collect())
            .collect();
        reader_ink::drawn(&strokes)
    } else {
        reader_ink::shape(&tables, &event.text, hand)
    };
    if drawing.strokes.is_empty() {
        return Err(Fail::usage("provide a supported signature in text or strokes"));
    }
    let color = if material == Material::Blood {
        [0.78, 0.008, 0.093]
    } else {
        [30. / 255., 33. / 255., 33. / 255.]
    };
    let frame = drawing.frame(material, color, drawing.duration + reader_ink::SETTLE);
    let rgba = reader_ink::raster(&frame, 1792, 640);
    let sign::Ink::Image { png } = sign::texture(1792, 640, &rgba).map_err(Fail::from)?.ink else {
        return Err(fault(Fault::Protocol));
    };
    let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    Ok(Texture {
        width,
        height,
        origin: [0, 0],
        rgba: Vec::new(),
        png,
    })
}
