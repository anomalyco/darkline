//! The files closed last as the start screen shows them (start.rs): how many pages each has, and
//! its first page drawn small, made on a worker as its tab closes. The session keeps the page
//! counts and the thumbnails' names (`session::RecentMeta`); the thumbnails are PNGs in the
//! cache's `recent` folder, named for the file's path and, after a dash, its size and modification
//! time when it closed. Launch never opens or looks at the files themselves: the thumbnails load on
//! a worker beside the session's restore, and a card is plain paper until its own comes. Without
//! folders (the browser, which keeps no recent files across visits) they last as long as the page.
//! An encrypted document gets none: its first page would sit unencrypted in the cache.

use crate::app::App;
use crate::background::Lane;
use crate::tab::Tab;
use reader_core::{CancelToken, Document, PixelRect, RenderRequest};
use rune::Pixels;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

/// A thumbnail's pixels: a 140 × 181 point card on a 2× screen (the shelf's smaller cards show
/// the same, scaled down). The page covers it, its top kept, as a page fills a card.
pub const THUMB: [u32; 2] = [280, 362];

/// What the start screen knows of a recent file without reading it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub pages: Option<u32>,
    /// Its thumbnail's name in the cache's `recent` folder (without `.png`).
    pub thumb: Option<String>,
}

pub struct Recents {
    pub meta: HashMap<PathBuf, Meta>,
    /// Thumbnails loaded or made, by name.
    shown: HashMap<String, Pixels>,
    lane: Option<Lane<Job>>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

impl Default for Recents {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { meta: HashMap::new(), shown: HashMap::new(), lane: None, tx, rx }
    }
}

enum Job {
    /// Read these thumbnails (at launch).
    Load(Vec<String>),
    /// Draw `doc`'s first page for `path`, then remove every thumbnail but `keep`'s (the recent
    /// files' path keys).
    Make { path: PathBuf, doc: Document, keep: Vec<String> },
}

struct Done {
    path: Option<PathBuf>,
    name: String,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Recents {
    /// The thumbnail of `path`, once loaded or made.
    pub fn thumb(&self, path: &Path) -> Option<&Pixels> {
        self.shown.get(self.meta.get(path)?.thumb.as_ref()?)
    }

    fn send(&mut self, job: Job) {
        if self.lane.is_none() {
            let dir = crate::app::app_dirs().map(|d| d.cache().join("recent"));
            let tx = self.tx.clone();
            self.lane = Lane::new("recent-thumbs", move |job| {
                work(dir.as_deref(), job, &tx);
                true
            })
            .ok();
        }
        if let Some(lane) = &self.lane {
            lane.send(job);
        }
    }
}

/// The session's recent files' page counts and thumbnails (`session::Session::recent_meta`): kept,
/// and their thumbnails loaded on a worker.
pub fn restore(s: &mut App, saved: &[crate::session::RecentMeta]) {
    let r = &mut s.recents;
    r.meta = saved.iter().filter(|m| s.recent.contains(&m.path)).map(|m| (m.path.clone(), Meta { pages: m.pages, thumb: m.thumb.clone() })).collect();
    let names: Vec<String> = r.meta.values().filter_map(|m| m.thumb.clone()).collect();
    if !names.is_empty() {
        r.send(Job::Load(names));
    }
}

/// What the session keeps, in `s.recent`'s order.
pub fn saved(s: &App) -> Vec<crate::session::RecentMeta> {
    s.recent
        .iter()
        .filter_map(|p| s.recents.meta.get(p).filter(|m| m.pages.is_some() || m.thumb.is_some()).map(|m| crate::session::RecentMeta { path: p.clone(), pages: m.pages, thumb: m.thumb.clone() }))
        .collect()
}

/// `tab` closed and went to the front of `s.recent`: its page count now, its thumbnail on a worker.
pub fn closed(s: &mut App, tab: &Tab) {
    let recent = &s.recent;
    let r = &mut s.recents;
    r.meta.retain(|p, _| recent.contains(p));
    let Some(doc) = &tab.doc else { return };
    r.meta.entry(tab.path.clone()).or_default().pages = Some(doc.page_count() as u32);
    if doc.is_encrypted() || doc.page_count() == 0 {
        return;
    }
    let keep = recent.iter().map(|p| path_key(p)).collect();
    r.send(Job::Make { path: tab.path.clone(), doc: doc.clone(), keep });
}

/// Thumbnails done on the worker: shown from this frame, and their names kept in the session.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    while let Ok(d) = s.recents.rx.try_recv() {
        let px = Pixels::new();
        px.set(d.w, d.h, d.rgba);
        if let Some(path) = d.path {
            let Some(m) = s.recents.meta.get_mut(&path) else { continue };
            m.thumb = Some(d.name.clone());
            s.mark_dirty();
        }
        s.recents.shown.insert(d.name, px);
        changed = true;
    }
    if changed {
        let r = &mut s.recents;
        let meta = &r.meta;
        r.shown.retain(|name, _| meta.values().any(|m| m.thumb.as_ref() == Some(name)));
    }
    changed
}

fn work(dir: Option<&Path>, job: Job, tx: &Sender<Done>) {
    match job {
        Job::Load(names) => {
            let Some(dir) = dir else { return };
            for name in names {
                if let Some((w, h, rgba)) = std::fs::read(dir.join(format!("{name}.png"))).ok().and_then(|b| decode(&b)) {
                    let _ = tx.send(Done { path: None, name, w, h, rgba });
                }
            }
        }
        Job::Make { path, doc, keep } => {
            let name = format!("{}-{}", path_key(&path), version_key(&path));
            let Some((w, h, rgba)) = render(&doc) else { return };
            drop(doc);
            if let Some(dir) = dir {
                let written = encode(w, h, &rgba).is_some_and(|png| reader_core::private::dir(dir).and_then(|_| reader_core::private::write(&dir.join(format!("{name}.png")), &png)).is_ok());
                if written {
                    sweep(dir, &keep, &name);
                }
            }
            let _ = tx.send(Done { path: Some(path), name, w, h, rgba });
        }
    }
    crate::boot::wake();
}

/// The first page, covering `THUMB` with its top kept, on white.
fn render(doc: &Document) -> Option<(u32, u32, Vec<u8>)> {
    let size = doc.page_size(0).ok().filter(|s| s.w > 0.0 && s.h > 0.0)?;
    let [tw, th] = THUMB;
    let scale = (tw as f32 / size.w).max(th as f32 / size.h);
    let full_w = (size.w * scale).round() as u32;
    let region = PixelRect { x: full_w.saturating_sub(tw) / 2, y: 0, w: tw, h: th };
    let req = RenderRequest { region: Some(region), display_list: false, ..RenderRequest::page(0, scale) };
    let bmp = doc.render(&req, &CancelToken::new()).ok()?;
    (bmp.width > 0 && bmp.height > 0).then_some((bmp.width, bmp.height, bmp.data))
}

fn encode(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut png = Vec::new();
    let mut e = png::Encoder::new(&mut png, w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().ok()?.write_image_data(rgba).ok()?;
    Some(png)
}

fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut r = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let [tw, th] = THUMB;
    let ok = info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight && info.width <= tw && info.height <= th;
    buf.truncate(info.buffer_size());
    ok.then_some((info.width, info.height, buf))
}

/// Remove the thumbnails of files no longer recent, and `name`'s file's older ones.
fn sweep(dir: &Path, keep: &[String], name: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let own = name.split('-').next().unwrap_or_default();
    for e in entries.flatten() {
        let file = e.file_name();
        let Some(stem) = file.to_str().and_then(|f| f.strip_suffix(".png")) else { continue };
        let key = stem.split('-').next().unwrap_or_default();
        if stem != name && (key == own || !keep.iter().any(|k| k == key)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A file's thumbnail key: its path, hashed (FNV-1a, stable across builds).
fn path_key(path: &Path) -> String {
    format!("{:016x}", fnv(path.as_os_str().as_encoded_bytes()))
}

/// The file as it was when it closed: its size and modification time, hashed. 0 when they can't
/// be read (the browser's files, which have no place on disk).
fn version_key(path: &Path) -> String {
    let v = std::fs::metadata(path).ok().map_or(0, |m| {
        let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        fnv(&[m.len().to_le_bytes().as_slice(), &t.to_le_bytes()].concat())
    });
    format!("{v:016x}")
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3))
}

