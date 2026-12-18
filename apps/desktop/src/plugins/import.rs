//! Bounded plugin package intake. Only the files the person explicitly selected are read:
//! one single-file TOML package, or the flat trio `plugin.toml` / `main.js` / `shade.wgsl`.
//! Plugin manifests are never used to resolve paths.

use super::install;
use crate::app::App;
use reader_i18n::t;
use reader_plugins::{Fault, MAX_PACKAGE_BYTES, MAX_SHADER_BYTES, MAX_SOURCE_BYTES, Package};
use rune::{FileDialogOptions, FileHandle, Tx};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Clone, Copy)]
enum Selection {
    Single,
    Flat,
}

#[derive(Default)]
pub struct Import {
    picking: bool,
    done: Option<Receiver<Result<Package, Fault>>>,
}

pub(super) fn busy(import: &Import) -> bool {
    import.picking || import.done.is_some()
}

pub fn import(s: &mut App, tx: &mut Tx) {
    if busy(&s.plugins.import) {
        return;
    }
    let options = FileDialogOptions {
        title: t::plugins_import().trim_end_matches('…').trim_end().to_owned(),
        ..Default::default()
    }
    .filter(t::plugins_title(), &["toml", "js", "wgsl"]);
    s.plugins.import.picking = true;
    tx.pick_files(options, |s: &mut App, result, _tx| match result {
        Ok(Some(handles)) if !handles.is_empty() => {
            s.plugins.import.picking = false;
            start(s, handles);
        }
        Ok(_) => s.plugins.import.picking = false,
        Err(_) => {
            s.plugins.import.picking = false;
            install(s, Err(Fault::Unavailable));
        }
    });
}

pub(super) fn poll(s: &mut App) -> bool {
    let result = s.plugins.import.done.as_ref().map(Receiver::try_recv);
    match result {
        Some(Ok(result)) => {
            s.plugins.import.done = None;
            install(s, result);
            true
        }
        Some(Err(TryRecvError::Disconnected)) => {
            s.plugins.import.done = None;
            install(s, Err(Fault::Unavailable));
            true
        }
        Some(Err(TryRecvError::Empty)) | None => false,
    }
}

fn start(s: &mut App, handles: Vec<FileHandle>) {
    let (done, rx) = mpsc::channel();
    let wake = s.waker.clone();
    s.plugins.import.done = Some(rx);

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = crate::background::spawn("plugin-import", move || {
            let result = read_native_selection(handles);
            let _ = done.send(result);
            if let Some(wake) = wake {
                wake();
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        match read_wasm_selection(handles).await {
            Ok(files) => {
                let _ = crate::background::spawn("plugin-import", move || {
                    let result = parse_files(files);
                    let _ = done.send(result);
                    if let Some(wake) = wake {
                        wake();
                    }
                });
            }
            Err(fault) => {
                let _ = done.send(Err(fault));
                if let Some(wake) = wake {
                    wake();
                }
            }
        }
    });
}

fn select(handles: &[FileHandle]) -> Result<Selection, Fault> {
    match handles {
        [_] => Ok(Selection::Single),
        many if (2..=3).contains(&many.len()) => {
            let (mut manifest, mut source, mut shader) = (false, false, false);
            for handle in many {
                match handle.name() {
                    "plugin.toml" if !manifest => manifest = true,
                    "main.js" if !source => source = true,
                    "shade.wgsl" if !shader => shader = true,
                    _ => return Err(Fault::Package),
                }
            }
            if manifest && source {
                Ok(Selection::Flat)
            } else {
                Err(Fault::Package)
            }
        }
        _ => Err(Fault::Package),
    }
}

fn cap(selection: Selection, name: &str) -> usize {
    match selection {
        Selection::Single => MAX_PACKAGE_BYTES,
        Selection::Flat => match name {
            "plugin.toml" => MAX_PACKAGE_BYTES,
            "main.js" => MAX_SOURCE_BYTES,
            "shade.wgsl" => MAX_SHADER_BYTES,
            _ => MAX_PACKAGE_BYTES,
        },
    }
}

fn parse_files(files: Vec<(String, Vec<u8>)>) -> Result<Package, Fault> {
    let mut total = 0usize;
    for (_, bytes) in &files {
        total = total.checked_add(bytes.len()).ok_or(Fault::Limit)?;
        if total > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
    }
    if files.len() == 1 {
        return Package::parse(&files[0].1);
    }
    parse_flat(files)
}

fn parse_flat(files: Vec<(String, Vec<u8>)>) -> Result<Package, Fault> {
    let (mut manifest, mut source, mut shader) = (None, None, None);
    for (name, bytes) in files {
        match name.as_str() {
            "plugin.toml" if manifest.is_none() => manifest = Some(bytes),
            "main.js" if source.is_none() => source = Some(bytes),
            "shade.wgsl" if shader.is_none() => shader = Some(bytes),
            _ => return Err(Fault::Package),
        }
    }
    let manifest = manifest.ok_or(Fault::Package)?;
    let source = source.ok_or(Fault::Package)?;
    let manifest = std::str::from_utf8(&manifest).map_err(|_| Fault::Package)?;
    let source = std::str::from_utf8(&source).map_err(|_| Fault::Package)?;
    let shader = shader
        .as_deref()
        .map(std::str::from_utf8)
        .transpose()
        .map_err(|_| Fault::Package)?;
    Package::new(manifest, source, shader)
}

#[cfg(not(target_arch = "wasm32"))]
fn native_size(handle: &FileHandle) -> Result<u64, Fault> {
    if let Some(path) = handle.path() {
        let meta = std::fs::metadata(path).map_err(|_| Fault::Package)?;
        if !meta.is_file() {
            return Err(Fault::Package);
        }
        Ok(meta.len())
    } else {
        handle.size().ok_or(Fault::Limit)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_native(handle: &FileHandle, cap: usize) -> Result<Vec<u8>, Fault> {
    if let Some(path) = handle.path() {
        let meta = std::fs::metadata(path).map_err(|_| Fault::Package)?;
        if !meta.is_file() {
            return Err(Fault::Package);
        }
        if meta.len() > cap as u64 {
            return Err(Fault::Limit);
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let mut file = options.open(path).map_err(|_| Fault::Package)?;
        let opened = file.metadata().map_err(|_| Fault::Package)?;
        if !opened.is_file() {
            return Err(Fault::Package);
        }
        if opened.len() > cap as u64 {
            return Err(Fault::Limit);
        }
        let mut bytes = Vec::with_capacity((opened.len() as usize).min(cap));
        file.by_ref()
            .take((cap as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| Fault::Package)?;
        if bytes.len() > cap {
            return Err(Fault::Limit);
        }
        Ok(bytes)
    } else {
        let size = handle.size().ok_or(Fault::Limit)?;
        if size > cap as u64 {
            return Err(Fault::Limit);
        }
        let bytes = handle
            .read_range_bytes(0, cap.saturating_add(1))
            .map_err(|_| Fault::Package)?;
        if bytes.len() > cap {
            return Err(Fault::Limit);
        }
        Ok(bytes)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_native_selection(handles: Vec<FileHandle>) -> Result<Package, Fault> {
    let selection = select(&handles)?;
    let mut total = 0u64;
    for handle in &handles {
        let size = native_size(handle)?;
        if size > cap(selection, handle.name()) as u64 {
            return Err(Fault::Limit);
        }
        total = total.checked_add(size).ok_or(Fault::Limit)?;
        if total > MAX_PACKAGE_BYTES as u64 {
            return Err(Fault::Limit);
        }
    }
    let mut files = Vec::with_capacity(handles.len());
    for handle in &handles {
        let bytes = read_native(handle, cap(selection, handle.name()))?;
        files.push((handle.name().to_owned(), bytes));
    }
    parse_files(files)
}

#[cfg(target_arch = "wasm32")]
fn wasm_size(handle: &FileHandle) -> Result<u64, Fault> {
    if let Some(file) = handle.js_file() {
        let size = js_sys::Reflect::get(&file, &wasm_bindgen::JsValue::from_str("size"))
            .ok()
            .and_then(|value| value.as_f64())
            .filter(|value| value.is_finite() && *value >= 0.0 && *value <= 9_007_199_254_740_991.0)
            .ok_or(Fault::Limit)?;
        return Ok(size as u64);
    }
    handle.size().ok_or(Fault::Limit)
}

#[cfg(target_arch = "wasm32")]
async fn read_wasm_selection(handles: Vec<FileHandle>) -> Result<Vec<(String, Vec<u8>)>, Fault> {
    let selection = select(&handles)?;
    let mut total = 0u64;
    for handle in &handles {
        let size = wasm_size(handle)?;
        if size > cap(selection, handle.name()) as u64 {
            return Err(Fault::Limit);
        }
        total = total.checked_add(size).ok_or(Fault::Limit)?;
        if total > MAX_PACKAGE_BYTES as u64 {
            return Err(Fault::Limit);
        }
    }
    let mut files = Vec::with_capacity(handles.len());
    for handle in &handles {
        let cap = cap(selection, handle.name());
        // Check File.size immediately before asking for arrayBuffer, and bound what comes back.
        if wasm_size(handle)? > cap as u64 {
            return Err(Fault::Limit);
        }
        let bytes = handle.read().await.map_err(|_| Fault::Package)?;
        if bytes.len() > cap {
            return Err(Fault::Limit);
        }
        files.push((handle.name().to_owned(), bytes));
    }
    Ok(files)
}
