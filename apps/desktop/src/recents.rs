//! The files closed last as the start screen shows them (start.rs): how many pages each has, and
//! its first page drawn small, made on a worker as its tab closes. The session keeps the page
//! counts and the thumbnails' names (`session::RecentMeta`); the thumbnails are PNGs in the
//! cache's `recent` folder, named for the file's path and, after a dash, its size and modification
//! time when it closed. Launch never opens or looks at the files themselves: the thumbnails load on
//! a worker beside the session's restore, and a card is plain paper until its own comes. Without
//! folders (the browser, which keeps no recent files across visits) they last as long as the page.
//! An encrypted document gets none: its first page would sit unencrypted in the cache.
//!
//! Settings ▸ General can turn the list off (`recent-files`, on by default): then no file closed
//! is added, and the list goes from the window, the session and the cache at once.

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

const SETTING: &str = "recent-files";

/// Whether the files closed last are kept and shown.
pub fn enabled() -> bool {
    crate::config::switch(SETTING).unwrap_or(true)
}

/// The switch turned.
pub fn set_enabled(s: &mut App, on: bool) {
    save_enabled(on);
    reread(s);
}

/// The setting written, for the touch surface's own switch (src/mobile_web.rs) as for this one.
pub fn save_enabled(on: bool) {
    crate::config::set(SETTING, (!on).then_some(false));
}

/// The setting read again: off, whatever is kept of the list goes.
pub fn reread(s: &mut App) {
    if !enabled() {
        clear(s);
    }
}

/// Forget the files closed last: the list, what the start screen knows of them, and their
/// thumbnails in the cache (on the worker, after any it's still making). The session is saved
/// again without them.
fn clear(s: &mut App) {
    #[cfg_attr(not(feature = "fs"), allow(unused_mut))]
    let mut keep: std::collections::HashSet<PathBuf> = s.tabs.iter().filter(|t| !t.start).map(|t| t.path.clone()).collect();
    #[cfg(feature = "fs")]
    for provider in crate::signatures::saved_providers(s.dirs.as_ref()) {
        if let Some(ca) = provider.ca_path.filter(|p| !p.is_empty()) {
            keep.insert(PathBuf::from(ca));
        }
    }
    crate::files::prune_scopes(&keep);
    let had = !s.recent.is_empty() || !s.recents.meta.is_empty();
    s.recent.clear();
    s.recents.meta.clear();
    s.recents.shown.clear();
    let dir = folder(s);
    s.recents.send(dir, Job::Clear);
    if had {
        s.mark_dirty();
    }
}

/// Forget one file: off the list, and its thumbnail out of memory and the cache (the file itself
/// stays).
pub fn remove(s: &mut App, path: &Path) {
    crate::files::forget_scope(path);
    let before = s.recent.len();
    s.recent.retain(|p| p != path);
    let meta = s.recents.meta.remove(path);
    if s.recent.len() == before && meta.is_none() {
        return;
    }
    if let Some(name) = meta.and_then(|m| m.thumb)
        && !s.recents.meta.values().any(|m| m.thumb.as_deref() == Some(name.as_str()))
    {
        s.recents.shown.remove(&name);
    }
    let dir = folder(s);
    if dir.is_some() {
        let keep = s.recent.iter().map(|p| path_key(p)).collect();
        s.recents.send(dir, Job::Sweep(keep));
    }
    s.mark_dirty();
}

/// Move a renamed file's recent entry in place, keeping its page count and dropping any stale
/// path-hashed thumbnail (it is regenerated under the new path when the tab next closes).
#[cfg(feature = "fs")]
pub fn rename(s: &mut App, from: &Path, to: &Path) {
    if from == to {
        return;
    }
    let mut changed = false;
    if let Some(pos) = s.recent.iter().position(|p| p == from) {
        s.recent[pos] = to.to_path_buf();
        let mut seen = false;
        s.recent.retain(|p| {
            if p == to {
                if seen { return false; }
                seen = true;
            }
            true
        });
        changed = true;
    }
    if let Some(mut meta) = s.recents.meta.remove(from) {
        if let Some(name) = meta.thumb.take()
            && !s.recents.meta.values().any(|m| m.thumb.as_deref() == Some(name.as_str()))
        {
            s.recents.shown.remove(&name);
        }
        s.recents.meta.insert(to.to_path_buf(), meta);
        changed = true;
    }
    if changed {
        let dir = folder(s);
        if dir.is_some() {
            let keep = s.recent.iter().map(|p| path_key(p)).collect();
            s.recents.send(dir, Job::Sweep(keep));
        }
        s.mark_dirty();
    }
}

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
    /// Remove every thumbnail but these files' (their path keys).
    Sweep(Vec<String>),
    /// Remove every thumbnail.
    Clear,
    /// Signal once every job queued before this one has finished (`flush`).
    #[cfg(feature = "threads")]
    Flush(std::sync::mpsc::SyncSender<()>),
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

    /// `dir`: the thumbnails' folder (`folder`), for the worker's first job.
    fn send(&mut self, dir: Option<PathBuf>, job: Job) {
        if self.lane.is_none() {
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

/// The app's thumbnails folder: the cache's `recent`.
fn folder(s: &App) -> Option<PathBuf> {
    s.dirs.as_ref().map(|d| d.cache().join("recent"))
}

/// The session's recent files' page counts and thumbnails (`session::Session::recent_meta`): kept,
/// and their thumbnails loaded on a worker.
pub fn restore(s: &mut App, saved: &[crate::session::RecentMeta]) {
    // Off (perhaps in a settings file copied here): none of the list is left in the cache either.
    if !enabled() {
        clear(s);
        return;
    }
    let dir = folder(s);
    let r = &mut s.recents;
    r.meta = saved.iter().filter(|m| s.recent.contains(&m.path)).map(|m| (m.path.clone(), Meta { pages: m.pages, thumb: m.thumb.clone() })).collect();
    let names: Vec<String> = r.meta.values().filter_map(|m| m.thumb.clone()).collect();
    if !names.is_empty() {
        r.send(dir, Job::Load(names));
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
    let _scope = crate::files::acquire_scope(&tab.path);
    let dir = folder(s);
    let recent = &s.recent;
    let r = &mut s.recents;
    r.meta.retain(|p, _| recent.contains(p));
    let Some(doc) = &tab.doc else { return };
    r.meta.entry(tab.path.clone()).or_default().pages = Some(doc.page_count() as u32);
    if doc.is_encrypted() || doc.page_count() == 0 {
        return;
    }
    let keep = recent.iter().map(|p| path_key(p)).collect();
    r.send(dir, Job::Make { path: tab.path.clone(), doc: doc.clone(), keep });
}

/// Wait briefly (up to 2 s, as `recovery::flush`) for queued thumbnail jobs to finish before
/// quitting, then drain their results so `save_session` keeps the thumbnail of a just-closed last
/// tab (#740). Without `threads` (the browser), recent files do not persist across visits and
/// blocking the single thread cannot drain `Lane`.
pub fn flush(s: &mut App) {
    #[cfg(feature = "threads")]
    if let Some(lane) = &s.recents.lane {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        lane.send(Job::Flush(done));
        let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
    }
    let _ = poll(s);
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
            let _scope = crate::files::acquire_scope(&path);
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
        Job::Sweep(keep) => {
            if let Some(dir) = dir {
                sweep(dir, &keep, "");
            }
            return;
        }
        Job::Clear => {
            if let Some(dir) = dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            return;
        }
        #[cfg(feature = "threads")]
        Job::Flush(done) => {
            let _ = done.send(());
            return;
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

/// Remove the thumbnails of files no longer recent, and `name`'s file's older ones (`name` empty:
/// only the former).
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

#[cfg(test)]
mod tests {
    use crate::app::App;
    use std::path::PathBuf;

    /// A tab on `path`, without its document (nothing to draw a thumbnail of).
    fn open(s: &mut App, path: &str) {
        s.tabs.push(crate::tab::Tab::new(s.next_id, PathBuf::from(path)));
        s.next_id += 1;
    }

    fn close(s: &mut App, path: &str) {
        let i = s.tabs.iter().position(|t| t.path == std::path::Path::new(path)).expect("open");
        s.close_tab(i);
    }

    /// #522: Keep recent files is on by default and lists each file closed; turned off, the list
    /// goes from the window and the session, and closing a file adds nothing until it's back on.
    /// #529: with Reopen documents on launch off, the session keeps no tabs to bring back.
    #[test]
    fn recent_files_and_reopen_switches() {
        let mut s = crate::app::init_headless();
        // No folders: no thumbnails folder for the worker, and no session written.
        s.dirs = None;
        s.tabs.clear();
        crate::config::with_test("version = 1\n", || {
            for p in ["/a.pdf", "/b.pdf", "/c.pdf"] {
                open(&mut s, p);
            }
            close(&mut s, "/a.pdf");
            close(&mut s, "/b.pdf");
            assert_eq!(s.recent, [PathBuf::from("/b.pdf"), PathBuf::from("/a.pdf")]);
            let saved = s.session();
            assert_eq!((saved.tabs.len(), saved.recent.len()), (1, 2));

            super::set_enabled(&mut s, false);
            crate::session::set_reopens(&mut s, false);
            assert_eq!((crate::config::switch("recent-files"), crate::config::switch("reopen-documents")), (Some(false), Some(false)));
            assert!(s.recent.is_empty() && s.recents.meta.is_empty());
            let saved = s.session();
            assert!(saved.recent.is_empty() && saved.tabs.is_empty() && saved.split.is_none());
            close(&mut s, "/c.pdf");
            assert!(s.recent.is_empty(), "a file closed while the list is off is kept");

            // Back on: the defaults again, nothing left in the file.
            super::set_enabled(&mut s, true);
            crate::session::set_reopens(&mut s, true);
            assert_eq!(crate::config::export(), "version = 1\n");
            open(&mut s, "/d.pdf");
            assert_eq!(s.session().tabs.len(), 1);
            close(&mut s, "/d.pdf");
            assert_eq!(s.recent, [PathBuf::from("/d.pdf")]);
        });
    }

    fn center(rt: &rune::Runtime<App>, key: &str) -> (f32, f32) {
        let (r, _) = rt.presented(key).unwrap_or_else(|| panic!("missing presented element {key}"));
        (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
    }

    fn start_runtime(size: (f32, f32), recent: Vec<PathBuf>) -> rune::Runtime<App> {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app(size).headless_runtime(size, rune::Env::new(false, 1.0));
        rt.update(|s, _| {
            s.dirs = None;
            s.tabs.clear();
            s.active = 0;
            s.sidebar = false;
            s.split = None;
            (s.viewport, s.canvas, s.scale) = ([size.0, size.1], [size.0, size.1], 1.0);
            s.recent = recent;
            s.recents.meta = s.recent.iter().map(|p| (p.clone(), super::Meta { pages: Some(2), thumb: None })).collect();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    /// #676 & #827: removing a recent file via the right-click menu or the hover/focus dismiss
    /// button never opens the PDF, leaves the file on disk, keeps the dismiss button hidden at
    /// rest, and returns the start screen to its empty drop card when the last entry goes.
    #[test]
    fn remove_recent_via_menu_and_hover_button() {
        let dir = std::env::temp_dir().join(format!("reader-recents-ui-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let sample = include_bytes!("../../sample/Sample.pdf");
        let (a, b, c) = (dir.join("alpha.pdf"), dir.join("beta.pdf"), dir.join("gamma.pdf"));
        for p in [&a, &b, &c] {
            std::fs::write(p, sample).unwrap();
        }

        let mut rt = start_runtime((1180.0, 860.0), vec![a.clone(), b.clone(), c.clone()]);
        assert!(rt.presented("recent").is_some());
        assert!(rt.presented("drop").is_none());

        // Calm at rest: every card's dismiss button has zero effective opacity.
        for i in 0..3 {
            let (_, opacity) = rt.presented(&format!("recent-{i}-remove")).expect("dismiss button mounted");
            assert_eq!(opacity, 0.0, "recent-{i}-remove must be invisible at rest");
        }

        // Keyboard focus on a card reveals its dismiss button, and leaves sibling cards calm.
        rt.update(|_, tx| tx.focus("recent-1", true));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.presented("recent-1-remove").unwrap().1, 1.0, "focus must reveal recent-1-remove");
        assert_eq!(rt.presented("recent-0-remove").unwrap().1, 0.0, "unfocused sibling stays hidden");

        // Right-clicking recent-0 opens its menu; picking "remove" drops alpha without opening it.
        let (x, y) = center(&rt, "recent-0");
        rt.button_down(x, y, rune::PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(x, y, rune::PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.own_menu.as_ref().is_some_and(|m| m.has_item("remove")), "right-click must open remove menu");
        rt.try_click("own-menu-remove").expect("click Remove from recents");
        rt.frame(1.0 / 60.0);
        assert!(rt.state.own_menu.is_none());
        assert_eq!(rt.state.recent, [b.clone(), c.clone()]);
        assert!(!rt.state.recents.meta.contains_key(&a));
        assert!(rt.state.tabs.is_empty(), "removing from menu must not open the file");
        assert!(a.exists(), "removing from recents must leave the PDF on disk");

        // Hovering recent-0 (now beta) reveals its dismiss button on the next frame; clicking it
        // removes beta without opening it.
        let (cx, cy) = center(&rt, "recent-0");
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.presented("recent-0-remove").unwrap().1, 1.0, "hover must reveal dismiss button immediately");
        let (rx, ry) = center(&rt, "recent-0-remove");
        rt.pointer_move(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.button_down(rx, ry, rune::PointerButton::Primary);
        rt.frame(1.0 / 60.0);
        rt.button_up(rx, ry, rune::PointerButton::Primary);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.recent, std::slice::from_ref(&c));
        assert!(rt.state.tabs.is_empty(), "clicking the dismiss button must not open the file");
        assert!(b.exists(), "removing via dismiss button must leave the PDF on disk");

        // Removing the last recent card returns the start screen to the empty drop card and sample.
        let (cx, cy) = center(&rt, "recent-0");
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        let (rx, ry) = center(&rt, "recent-0-remove");
        rt.pointer_move(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.button_down(rx, ry, rune::PointerButton::Primary);
        rt.frame(1.0 / 60.0);
        rt.button_up(rx, ry, rune::PointerButton::Primary);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.recent.is_empty() && rt.state.recents.meta.is_empty());
        assert!(rt.state.tabs.is_empty());
        assert!(rt.presented("recent").is_none(), "recent shelf must disappear when empty");
        assert!(rt.presented("drop").is_some(), "empty drop card must return");
        assert!(rt.presented("sample").is_some(), "sample action must return when no recents remain");
        assert!(c.exists());

        // Narrow pane (rows layout): hover dismiss button is hidden at rest and removes without
        // opening the file.
        let mut narrow = start_runtime((280.0, 600.0), vec![a.clone()]);
        assert!(narrow.presented("drop-tile").is_none(), "narrow pane uses rows, not the card shelf");
        assert_eq!(narrow.presented("recent-0-remove").unwrap().1, 0.0);
        let (nx, ny) = center(&narrow, "recent-0");
        narrow.pointer_move(nx, ny);
        narrow.frame(1.0 / 60.0);
        assert_eq!(narrow.presented("recent-0-remove").unwrap().1, 1.0);
        let (rx, ry) = center(&narrow, "recent-0-remove");
        narrow.pointer_move(rx, ry);
        narrow.frame(1.0 / 60.0);
        narrow.button_down(rx, ry, rune::PointerButton::Primary);
        narrow.frame(1.0 / 60.0);
        narrow.button_up(rx, ry, rune::PointerButton::Primary);
        narrow.frame(1.0 / 60.0);
        assert!(
            narrow.state.recent.is_empty(),
            "row={:?} remove={:?} tabs={} recent={:?}",
            narrow.presented("recent-0"),
            narrow.presented("recent-0-remove"),
            narrow.state.tabs.len(),
            narrow.state.recent,
        );
        assert!(narrow.state.tabs.is_empty(), "clicking row dismiss must not open the file");
        assert!(narrow.presented("drop").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Removing a recent file evicts its in-memory thumbnail, sweeps only its cached PNG, is a
    /// no-op for unknown paths, and persists across a session save/load round-trip.
    #[test]
    fn remove_recent_persists_across_session_round_trip() {
        let dir = std::env::temp_dir().join(format!("reader-recents-persist-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let state_dir = dir.join("state");
        let cache_dir = dir.join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        let (a, b) = (PathBuf::from("/docs/a.pdf"), PathBuf::from("/docs/b.pdf"));
        let thumb_a = format!("{}-0000000000000001", super::path_key(&a));
        let thumb_b = format!("{}-0000000000000002", super::path_key(&b));
        std::fs::write(cache_dir.join(format!("{thumb_a}.png")), b"a").unwrap();
        std::fs::write(cache_dir.join(format!("{thumb_b}.png")), b"b").unwrap();

        crate::config::with_test("version = 1\n", || {
            let mut s = crate::app::init_headless();
            s.dirs = None;
            s.tabs.clear();
            s.recent = vec![a.clone(), b.clone()];
            s.recents.meta.insert(a.clone(), super::Meta { pages: Some(3), thumb: Some(thumb_a.clone()) });
            s.recents.meta.insert(b.clone(), super::Meta { pages: Some(7), thumb: Some(thumb_b.clone()) });
            s.recents.shown.insert(thumb_a.clone(), rune::Pixels::new());
            s.recents.shown.insert(thumb_b.clone(), rune::Pixels::new());

            // Unknown path leaves everything intact.
            super::remove(&mut s, std::path::Path::new("/docs/missing.pdf"));
            assert_eq!(s.recent, [a.clone(), b.clone()]);
            assert_eq!(s.recents.shown.len(), 2);

            super::remove(&mut s, &a);
            assert_eq!(s.recent, std::slice::from_ref(&b));
            assert!(!s.recents.meta.contains_key(&a));
            assert!(!s.recents.shown.contains_key(&thumb_a), "removed thumbnail pixels must be evicted");
            assert!(s.recents.shown.contains_key(&thumb_b));

            // Sweep removes only the forgotten file's cached PNG.
            let keep: Vec<String> = s.recent.iter().map(|p| super::path_key(p)).collect();
            super::sweep(&cache_dir, &keep, "");
            assert!(!cache_dir.join(format!("{thumb_a}.png")).exists());
            assert!(cache_dir.join(format!("{thumb_b}.png")).exists());

            // Session round-trip keeps only b and its metadata.
            crate::session::save(&state_dir, &s.session()).unwrap();
            let loaded = crate::session::load_for_launch(&state_dir).expect("saved session");
            assert_eq!(loaded.recent, std::slice::from_ref(&b));
            assert_eq!(loaded.recent_meta.len(), 1);
            assert_eq!(loaded.recent_meta[0].path, b);
            assert_eq!(loaded.recent_meta[0].pages, Some(7));

            let mut restored = crate::app::init_headless();
            restored.dirs = None;
            restored.recent = loaded.recent;
            super::restore(&mut restored, &loaded.recent_meta);
            assert_eq!(restored.recent, std::slice::from_ref(&b));
            assert_eq!(restored.recents.meta.get(&b).and_then(|m| m.pages), Some(7));
            assert!(!restored.recents.meta.contains_key(&a));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}

