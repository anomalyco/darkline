//! `plugin`: run one plugin package once on one Event, with only the capabilities granted on
//! the command line. The host is `reader_plugins::Instance`; the VM and renderer are its own.

use crate::Global;
use crate::out::{Fail, line, print_json, schema};
use clap::Args;
use reader_plugins::{Capability, Control, Edit, Event, Fault, Frame, Instance, Package, Texture};
use schemars::JsonSchema;
use serde::Serialize;
use std::io::Read;
use std::time::Duration;

/// A valid Event is bounded by the protocol; this bounds the JSON read before parsing.
const MAX_EVENT_BYTES: usize = 256 * 1024;

#[derive(Args, Debug)]
pub struct PluginArgs {
    /// A plugin package TOML file (`-` reads it from stdin), or a bundled plugin: liquid-ink or inspector.
    pub package: String,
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
    storage: std::collections::BTreeMap<String, String>,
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
    Ok(match code {
        "document.read" => Capability::DocumentRead,
        "document.edit" => Capability::DocumentEdit,
        "ui.surface" => Capability::UiSurface,
        "canvas.shader" => Capability::CanvasShader,
        "gpu.offscreen" => Capability::GpuOffscreen,
        "storage.local" => Capability::StorageLocal,
        "output.text" => Capability::TextOutput,
        _ => {
            return Err(Fail::usage(format!(
                "--grant {code}: give document.read, document.edit, ui.surface, canvas.shader, gpu.offscreen, storage.local or output.text"
            )));
        }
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
    String::from_utf8(bytes)
        .map_err(|_| Fail::new("plugin_package", 2, format!("{from}: not UTF-8")).file(from))
}

fn from_name(path: &str) -> &str {
    if path == "-" { "stdin" } else { path }
}

/// Parse one package file (or stdin). A package with --source reads
/// only the explicitly named script and shader; nothing beside plugin.toml is discovered.
fn load_package(a: &PluginArgs) -> Result<Package, Fail> {
    let from = from_name(&a.package);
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

pub fn run(a: &PluginArgs, g: &Global) -> Result<(), Fail> {
    let stdin_uses = [
        a.package == "-",
        a.event.as_deref() == Some("-"),
        a.event_file.as_deref() == Some("-"),
        a.source.as_deref() == Some("-"),
        a.shader.as_deref() == Some("-"),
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
    let input = (builtin.is_none() && a.package != "-").then_some(a.package.as_str());
    let package = match builtin { Some(package) => package, None => load_package(a)? };
    let event = read_event(a)?;
    if let Some(out) = &a.output {
        if out == "-" {
            return Err(Fail::usage("give a file path: the result is JSON on stdout"));
        }
        let mut inputs: Vec<String> = Vec::new();
        if let Some(p) = input {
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
        crate::write::check_not_input(out, &inputs)?;
    }
    let mut grants = Vec::new();
    for code in &a.grants {
        let c = capability(code)?;
        if grants.contains(&c) {
            return Err(Fail::usage(format!("--grant {code} given more than once")));
        }
        grants.push(c);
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
    let mut instance = Instance::start(package, &grants).map_err(fault)?;
    instance.submit(event).map_err(fault)?;
    let frame = wait(&mut instance)?;
    let storage = instance.storage().clone();
    let (path, text_path) = if let Some(out) = &a.output {
        if let Some(tex) = frame.texture.as_ref() {
            crate::write::write_file(out, &tex.png)?;
            (Some(out.as_str()), None)
        } else if let Some(text) = frame.output.as_ref() {
            crate::write::write_file(out, text.as_bytes())?;
            (None, Some(out.as_str()))
        } else {
            return Err(
                Fail::new("no_texture", 6, "the plugin returned neither a canvas texture nor text output")
                    .hint("write output only for an action that draws with the canvas capability or returns output text"),
            );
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
            storage,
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
    for (k, v) in &storage {
        line(format!("storage: {k} = {v}"))?;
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
