//! Figures' images saved as files beside the output (`<name>_images/image-12.png`, by the image's
//! object; `inline-p3-1.png` for one inline in page 3's content), through `reader-ops`' image
//! extraction: JPEG and JPEG 2000 as stored, anything else as PNG. Named by what they are, not by
//! which page got to them first (pages are read in parallel): the same each run.

use crate::ImageWriter;
use reader_core::Rect;
use reader_ops::inspect::{ExtractMode, Inspector, PixelData};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Images smaller than this on their longer side are icons and rules, not figures.
const MIN_PIXELS: u32 = 32;

type SavedImage = Arc<OnceLock<Option<String>>>;

pub struct ImageFiles<'a> {
    insp: &'a Inspector,
    /// Where the files go.
    dir: PathBuf,
    /// How the output refers to `dir` (relative to the output's folder).
    href: String,
    /// When the Markdown file itself is in this directory, leave its name free.
    reserved: Option<String>,
    /// Each image saved once, by id, even when drawn on many pages.
    saved: Mutex<HashMap<String, SavedImage>>,
    errors: Mutex<Vec<String>>,
    /// Paths that must not be overwritten (the command's inputs).
    blocked: HashSet<PathBuf>,
    /// The first input path an image would have overwritten.
    refused: Mutex<Option<PathBuf>>,
}

impl<'a> ImageFiles<'a> {
    /// Save into `dir` (made when the first image is saved); the output refers to it as `href`.
    pub fn new(insp: &'a Inspector, dir: impl Into<PathBuf>, href: impl Into<String>) -> Self {
        Self { insp, dir: dir.into(), href: normalize_href(href.into()), reserved: None, saved: Mutex::new(HashMap::new()), errors: Mutex::new(Vec::new()), blocked: HashSet::new(), refused: Mutex::new(None) }
    }

    /// Resolve an explicit image directory relative to the document that links to it.
    pub fn for_output(insp: &'a Inspector, dir: &Path, output: &Path) -> Self {
        let base = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let href = relative_dir(dir, base).unwrap_or_else(|| dir.to_owned());
        let mut files = Self::new(insp, dir, href.to_string_lossy());
        if href.as_os_str().is_empty() || base.canonicalize().is_ok_and(|b| dir.canonicalize().is_ok_and(|d| b == d)) {
            files.reserved = output.file_name().map(|s| s.to_string_lossy().into_owned());
        }
        files
    }

    pub fn with_blocked(mut self, blocked: HashSet<PathBuf>) -> Self {
        self.blocked = blocked;
        self
    }

    /// The input path an image would have overwritten, if any.
    pub fn refused(&self) -> Option<PathBuf> {
        self.refused.lock().unwrap().clone()
    }

    fn is_blocked(&self, path: &std::path::Path) -> bool {
        self.blocked.contains(path) || path.canonicalize().is_ok_and(|p| self.blocked.contains(&p))
    }

    /// Files that couldn't be written.
    pub fn errors(&self) -> Vec<String> {
        self.errors.lock().unwrap().clone()
    }
}

// Links in Markdown use "/" on every platform, and Windows verbatim prefixes would otherwise
// escape the drive-letter colon.
fn normalize_href(href: String) -> String {
    let href = href.replace(std::path::MAIN_SEPARATOR, "/");
    if cfg!(windows)
        && href.starts_with("//?/")
        && href.as_bytes().get(4).is_some_and(u8::is_ascii_alphabetic)
        && href.as_bytes().get(5..7) == Some(b":/")
    {
        return href[4..].to_string();
    }
    href
}

// Canonicalize the part of a path that exists, keeping any trailing components (including "..").
fn canonicalize_existing(path: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    let mut cur = abs.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(mut canon) = cur.canonicalize() {
            for part in tail.iter().rev() {
                canon.push(part);
            }
            return Some(canon);
        }
        let Some(parent) = cur.parent() else { return Some(abs) };
        tail.push(cur.components().next_back()?.as_os_str().to_os_string());
        cur = parent;
    }
}

// The directory may be a sibling of the Markdown folder, or may not exist yet.
fn relative_dir(dir: &Path, base: &Path) -> Option<PathBuf> {
    if let Ok(child) = dir.strip_prefix(base) {
        return Some(child.to_owned());
    }
    let dir = canonicalize_existing(dir)?;
    let base = canonicalize_existing(base)?;
    // Counting ".." as a directory would climb too far.
    if base.components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    let common = base.ancestors().find(|p| dir.starts_with(p))?;
    let mut link = PathBuf::new();
    for _ in base.strip_prefix(common).ok()?.components() {
        link.push("..");
    }
    Some(link.join(dir.strip_prefix(common).ok()?))
}

// Object numbers are local to a PDF, but exports can share an image directory.
// Reuse identical images on a repeat export, but never truncate an existing file.
fn save_image(dir: &Path, reserved: Option<&str>, stem: &str, ext: &str, bytes: &[u8]) -> io::Result<String> {
    std::fs::create_dir_all(dir)?;
    for i in 0..1000 {
        let name = if i == 0 { format!("{stem}.{ext}") } else { format!("{stem}_{i}.{ext}") };
        if reserved.is_some_and(|r| r.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let path = dir.join(&name);
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(bytes) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(name);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if same_bytes(&path, bytes) {
                    return Ok(name);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free image name"))
}

fn same_bytes(path: &Path, bytes: &[u8]) -> bool {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(mut file) = reader_ops::pdf::durable::open_nofollow(path) else { return false };
    if !file.metadata().is_ok_and(|m| m.len() == bytes.len() as u64) {
        return false;
    }
    let mut buf = [0; 8192];
    bytes.chunks(buf.len()).all(|chunk| file.read_exact(&mut buf[..chunk.len()]).is_ok() && &buf[..chunk.len()] == chunk)
}

fn png(w: u32, h: u32, channels: u8, data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(match channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        _ => png::ColorType::Rgba,
    });
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let mut wr = e.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(data).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

impl ImageWriter for ImageFiles<'_> {
    fn page_images(&self, page: usize) -> Vec<(Rect, String)> {
        // The page's own images, each read here: whether one is linked mustn't depend on another
        // page having saved it yet. The first page to an image writes its file.
        let Ok(mut r) = self.insp.page_images(page, Some(ExtractMode::Original), &Mutex::new(HashSet::new())) else { return Vec::new() };
        let big: HashSet<String> = r.images.iter().filter(|i| i.width.max(i.height) >= MIN_PIXELS).map(|i| i.id.clone()).collect();
        let mut links: HashMap<String, String> = HashMap::new();
        for (id, px) in std::mem::take(&mut r.pixels) {
            if !big.contains(&id) {
                continue;
            }
            let ext = match &px {
                PixelData::Encoded { ext, .. } => *ext,
                PixelData::Raw { .. } => "png",
            };
            let stem = match id.split_once(' ') {
                Some((obj, "0")) => format!("image-{obj}"),
                Some((obj, generation)) => format!("image-{obj}-{generation}"),
                None => id.clone(),
            };
            // Pages that share a figure need the same link, even if its first name
            // was taken. Keep encoding and writing unrelated figures in parallel.
            let saved = self.saved.lock().unwrap().entry(id.clone()).or_default().clone();
            let link = saved.get_or_init(|| {
                let target = self.dir.join(format!("{stem}.{ext}"));
                if let Some(blocked) = [&self.dir, &target].into_iter().find(|p| self.is_blocked(p)) {
                    let mut refused = self.refused.lock().unwrap();
                    if refused.is_none() {
                        *refused = Some(blocked.clone());
                    }
                    drop(refused);
                    self.errors.lock().unwrap().push(format!("{}: is an input file", blocked.display()));
                    return None;
                }
                let bytes = match px {
                    PixelData::Encoded { bytes, .. } => Ok(bytes),
                    PixelData::Raw { width, height, channels, data } => png(width, height, channels, &data),
                };
                match bytes.and_then(|b| save_image(&self.dir, self.reserved.as_deref(), &stem, ext, &b).map_err(|e| e.to_string())) {
                    Ok(name) if self.href.is_empty() => Some(name),
                    Ok(name) => Some(format!("{}/{name}", self.href.trim_end_matches('/'))),
                    Err(e) => {
                        self.errors.lock().unwrap().push(format!("{}: {e}", target.display()));
                        None
                    }
                }
            });
            if let Some(link) = link {
                links.insert(id, link.clone());
            }
        }
        r.placements
            .iter()
            .filter_map(|p| {
                let [x0, y0, x1, y1] = p.bbox;
                links.get(&p.image).map(|path| (Rect::new(x0, y0, x1, y1), path.clone()))
            })
            .collect()
    }
}
