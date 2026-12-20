//! Bounded plugin package intake. Only the files the person explicitly selected are read:
//! one single-file TOML package, or flat `plugin.toml` / `main.js` with an optional legacy
//! `shade.wgsl` and any assets the manifest declares by flat file name.
//! Plugin manifests are never used to resolve paths.

use super::install;
use crate::app::App;
use reader_i18n::t;
use reader_plugins::{
    Fault, MAX_ASSET_BYTES, MAX_ASSETS_BYTES, MAX_PACKAGE_BYTES, MAX_SHADER_BYTES, MAX_SOURCE_BYTES, Package,
};
use rune::{FileDialogOptions, FileHandle, Tx};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const MAX_FLAT_FILES: usize = 64;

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
    .filter(t::plugins_title(), &["toml", "js", "wgsl", "*"]);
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

fn flat_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.contains("..")
        && !name.chars().any(char::is_control)
}

fn select(handles: &[FileHandle]) -> Result<Selection, Fault> {
    match handles {
        [_] => Ok(Selection::Single),
        many if (2..=MAX_FLAT_FILES).contains(&many.len()) => {
            let mut names = BTreeSet::new();
            let (mut manifest, mut source) = (false, false);
            for handle in many {
                let name = handle.name();
                if !flat_name(name) || !names.insert(name.to_owned()) {
                    return Err(Fault::Package);
                }
                match name {
                    "plugin.toml" => manifest = true,
                    "main.js" => source = true,
                    _ => {}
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

#[derive(Clone, Copy)]
enum FlatKind {
    Manifest,
    Source,
    Asset,
    LegacyShader,
}

fn validate_flat(names: &[String], declared: &BTreeMap<String, String>) -> Result<(), Fault> {
    let files: BTreeSet<&str> = declared.values().map(String::as_str).collect();
    for name in names {
        if name == "plugin.toml" || name == "main.js" || files.contains(name.as_str()) {
            continue;
        }
        if name == "shade.wgsl" {
            continue;
        }
        return Err(Fault::Package);
    }
    if files.iter().any(|file| !names.iter().any(|name| name == file)) {
        return Err(Fault::Package);
    }
    Ok(())
}

fn flat_kind(name: &str, declared: &BTreeMap<String, String>) -> FlatKind {
    if name == "plugin.toml" {
        FlatKind::Manifest
    } else if name == "main.js" {
        FlatKind::Source
    } else if declared.values().any(|file| file == name) {
        FlatKind::Asset
    } else {
        FlatKind::LegacyShader
    }
}

fn flat_cap(kind: FlatKind) -> usize {
    match kind {
        FlatKind::Manifest => MAX_PACKAGE_BYTES,
        FlatKind::Source => MAX_SOURCE_BYTES,
        FlatKind::Asset => MAX_ASSET_BYTES,
        FlatKind::LegacyShader => MAX_SHADER_BYTES,
    }
}

fn parse_files(files: Vec<(String, Vec<u8>)>) -> Result<Package, Fault> {
    if files.len() == 1 {
        return Package::parse(&files[0].1);
    }
    parse_flat(files)
}

fn declared_assets(manifest: &str) -> Result<BTreeMap<String, String>, Fault> {
    let document: toml_edit::DocumentMut = manifest.parse().map_err(|_| Fault::Package)?;
    let Some(assets) = document.get("assets") else {
        return Ok(BTreeMap::new());
    };
    let table = assets.as_table().ok_or(Fault::Package)?;
    let mut declared = BTreeMap::new();
    for (name, value) in table.iter() {
        let file = value.as_str().ok_or(Fault::Package)?;
        if !flat_name(file) || matches!(file, "plugin.toml" | "main.js") {
            return Err(Fault::Package);
        }
        declared.insert(name.to_owned(), file.to_owned());
    }
    Ok(declared)
}

fn parse_flat(files: Vec<(String, Vec<u8>)>) -> Result<Package, Fault> {
    let (mut manifest, mut source) = (None, None);
    let mut extra = BTreeMap::new();
    for (name, bytes) in files {
        match name.as_str() {
            "plugin.toml" if manifest.is_none() => manifest = Some(bytes),
            "main.js" if source.is_none() => source = Some(bytes),
            _ if !extra.contains_key(&name) => {
                extra.insert(name, bytes);
            }
            _ => return Err(Fault::Package),
        }
    }
    let manifest = manifest.ok_or(Fault::Package)?;
    let source = source.ok_or(Fault::Package)?;
    let manifest = std::str::from_utf8(&manifest).map_err(|_| Fault::Package)?;
    let source = std::str::from_utf8(&source).map_err(|_| Fault::Package)?;
    let declared = declared_assets(manifest)?;
    let mut assets = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut legacy_shader = None;
    for (name, bytes) in extra {
        let mut used = false;
        for (logical, file) in &declared {
            if file == &name {
                assets.insert(logical.clone(), bytes.clone());
                used = true;
            }
        }
        if used {
            seen.insert(name);
        } else if name == "shade.wgsl" {
            legacy_shader = Some(std::str::from_utf8(&bytes).map_err(|_| Fault::Package)?.to_owned());
        } else {
            return Err(Fault::Package);
        }
    }
    if declared.values().any(|file| !seen.contains(file)) {
        return Err(Fault::Package);
    }
    if declared.is_empty() {
        Package::new(manifest, source, legacy_shader.as_deref())
    } else {
        let mut package = Package::with_assets(manifest, source, assets)?;
        if let Some(shader) = legacy_shader {
            package.shader = Some(shader);
            package.validate()?;
        }
        Ok(package)
    }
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
        use std::io::Read;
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

fn account(kind: FlatKind, len: usize, text: &mut usize, assets: &mut usize) -> Result<(), Fault> {
    match kind {
        FlatKind::Manifest => {}
        FlatKind::Source | FlatKind::LegacyShader => {
            *text = text.checked_add(len).ok_or(Fault::Limit)?;
            if *text > MAX_PACKAGE_BYTES {
                return Err(Fault::Limit);
            }
        }
        FlatKind::Asset => {
            *assets = assets.checked_add(len).ok_or(Fault::Limit)?;
            if *assets > MAX_ASSETS_BYTES {
                return Err(Fault::Limit);
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn read_native_selection(handles: Vec<FileHandle>) -> Result<Package, Fault> {
    if matches!(select(&handles)?, Selection::Single) {
        let handle = &handles[0];
        if native_size(handle)? > MAX_PACKAGE_BYTES as u64 {
            return Err(Fault::Limit);
        }
        return Package::parse(&read_native(handle, MAX_PACKAGE_BYTES)?);
    }
    let manifest_handle = handles
        .iter()
        .find(|handle| handle.name() == "plugin.toml")
        .ok_or(Fault::Package)?;
    if native_size(manifest_handle)? > MAX_PACKAGE_BYTES as u64 {
        return Err(Fault::Limit);
    }
    let manifest_bytes = read_native(manifest_handle, MAX_PACKAGE_BYTES)?;
    let manifest = std::str::from_utf8(&manifest_bytes).map_err(|_| Fault::Package)?;
    let declared = declared_assets(manifest)?;
    let names: Vec<String> = handles.iter().map(|handle| handle.name().to_owned()).collect();
    validate_flat(&names, &declared)?;
    let (mut text, mut assets) = (manifest_bytes.len(), 0usize);
    for handle in &handles {
        if handle.name() == "plugin.toml" {
            continue;
        }
        let kind = flat_kind(handle.name(), &declared);
        let cap = flat_cap(kind);
        let size = native_size(handle)?;
        if size > cap as u64 {
            return Err(Fault::Limit);
        }
        account(
            kind,
            usize::try_from(size).map_err(|_| Fault::Limit)?,
            &mut text,
            &mut assets,
        )?;
    }
    let mut files = Vec::with_capacity(handles.len());
    files.push(("plugin.toml".to_owned(), manifest_bytes));
    let (mut text, mut assets) = (files[0].1.len(), 0usize);
    for handle in &handles {
        if handle.name() == "plugin.toml" {
            continue;
        }
        let kind = flat_kind(handle.name(), &declared);
        let bytes = read_native(handle, flat_cap(kind))?;
        account(kind, bytes.len(), &mut text, &mut assets)?;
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
    if matches!(select(&handles)?, Selection::Single) {
        let handle = &handles[0];
        // Check File.size immediately before asking for arrayBuffer, and bound what comes back.
        if wasm_size(handle)? > MAX_PACKAGE_BYTES as u64 {
            return Err(Fault::Limit);
        }
        let bytes = handle.read().await.map_err(|_| Fault::Package)?;
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        return Ok(vec![(handle.name().to_owned(), bytes)]);
    }
    let manifest_index = handles
        .iter()
        .position(|handle| handle.name() == "plugin.toml")
        .ok_or(Fault::Package)?;
    if wasm_size(&handles[manifest_index])? > MAX_PACKAGE_BYTES as u64 {
        return Err(Fault::Limit);
    }
    let manifest_bytes = handles[manifest_index].read().await.map_err(|_| Fault::Package)?;
    if manifest_bytes.len() > MAX_PACKAGE_BYTES {
        return Err(Fault::Limit);
    }
    let manifest = std::str::from_utf8(&manifest_bytes).map_err(|_| Fault::Package)?;
    let declared = declared_assets(manifest)?;
    let names: Vec<String> = handles.iter().map(|handle| handle.name().to_owned()).collect();
    validate_flat(&names, &declared)?;
    let (mut text, mut assets) = (manifest_bytes.len(), 0usize);
    for (index, handle) in handles.iter().enumerate() {
        if index == manifest_index {
            continue;
        }
        let kind = flat_kind(handle.name(), &declared);
        let cap = flat_cap(kind);
        if wasm_size(handle)? > cap as u64 {
            return Err(Fault::Limit);
        }
        account(
            kind,
            usize::try_from(wasm_size(handle)?).map_err(|_| Fault::Limit)?,
            &mut text,
            &mut assets,
        )?;
    }
    let mut files = Vec::with_capacity(handles.len());
    files.push(("plugin.toml".to_owned(), manifest_bytes));
    let (mut text, mut assets) = (files[0].1.len(), 0usize);
    for (index, handle) in handles.iter().enumerate() {
        if index == manifest_index {
            continue;
        }
        let kind = flat_kind(handle.name(), &declared);
        let cap = flat_cap(kind);
        if wasm_size(handle)? > cap as u64 {
            return Err(Fault::Limit);
        }
        let bytes = handle.read().await.map_err(|_| Fault::Package)?;
        if bytes.len() > cap {
            return Err(Fault::Limit);
        }
        account(kind, bytes.len(), &mut text, &mut assets)?;
        files.push((handle.name().to_owned(), bytes));
    }
    Ok(files)
}
