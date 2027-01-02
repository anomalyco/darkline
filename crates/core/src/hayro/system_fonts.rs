//! Fonts a PDF names but doesn't embed, for the scripts the standard 14 can't draw: a CID font
//! of the Adobe-Japan1, GB1, CNS1 or Korea1 collection gets the system's font for that language
//! (CoreText, DirectWrite, fontconfig, Android's list, through fontique), picked by the font's
//! flags (serif, bold, italic) as Poppler and PDFium do. hayro maps the CIDs to the substitute's
//! glyphs through Unicode (the collection's UCS2 CMap). The system's font list is read on the
//! first such font and never otherwise; everything else goes to hayro's own resolver.
//!
//! A simple font named but not embedded that isn't one of the standard 14 (Verdana-Bold, Tahoma)
//! gets the system's font of that family when it has one (`by_name`), as Poppler and PDFium do;
//! without it, hayro fits a standard font to the font's widths.
//!
//! Constructing `fontique::Collection` with `system_fonts: true` enumerates and parses every
//! installed font on the machine (and wakes CoreText's `fontd` IPC on macOS or loads fontconfig
//! on Linux: ~17–45 ms cold). To keep first-page opens snappy, `by_name`, `named` and `cjk`
//! first list the OS's standard font directories (`read_dir` only, ~0.3 ms) and register only
//! matching font files into a lightweight `system_fonts: false` collection, verifying their real
//! SFNT family names and charmaps through fontique. If no filename matches, a lazy parallel scan
//! reads only each file's SFNT `name` table (never whole font files) before falling back to the
//! full `fontique` collection where the OS may keep fonts outside standard directories.
//!
//! The editor sets text a document's fonts lack (a form value in Japanese) in the system's font
//! for it too (`covering`).

use fontique::{
    Attributes, Blob, Collection, CollectionOptions, FallbackKey, FamilyId, FontStyle, FontWeight,
    FontWidth, GenericFamily, Language, QueryFamily, QueryStatus, Script, SourceCache,
};
use hayro_interpret::FontResolverFn;
use hayro_interpret::font::{FallbackFontQuery, FontData, FontQuery};
use hayro_interpret::hayro_cmap::CidFamily;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use unicode_normalization::UnicodeNormalization;

/// What a substitute is chosen by: the language, and serif, bold, italic.
type Key = (&'static str, bool, bool, bool);

struct System {
    collection: Collection,
    sources: SourceCache,
    chosen: HashMap<Key, Option<(FontData, u32)>>,
    /// Index display names only when matching a page's fonts, once for the whole collection.
    families: Option<HashMap<String, String>>,
    /// `named`'s answers: (the family's letters and digits, bold, italic).
    named: HashMap<(String, bool, bool), Option<(FontData, u32)>>,
}

struct FontFile {
    /// ASCII-alphanumeric lowercased filename stem (no extension).
    stem_key: String,
    /// NFC-normalized, lowercased filename (for matching CJK names on NFD filesystems like APFS).
    name_nfc: String,
    path: PathBuf,
}

struct FastFonts {
    files: Vec<FontFile>,
    collection: Collection,
    sources: SourceCache,
    loaded: HashMap<PathBuf, Vec<FamilyId>>,
    /// Lazy map from normalized SFNT family name (`nameID` 1 and 16) to indices in `files`.
    family_index: Option<HashMap<String, Vec<usize>>>,
    /// Resolved `named` hits (misses fall through to `named_full`, which caches them).
    named: HashMap<(String, bool, bool), Option<(FontData, u32)>>,
    /// Resolved `cjk` answers.
    cjk: HashMap<Key, Option<(FontData, u32)>>,
}

static SYSTEM: OnceLock<Mutex<System>> = OnceLock::new();
static FAST: OnceLock<Mutex<FastFonts>> = OnceLock::new();

/// `base`, with the system's fonts for non-embedded Chinese, Japanese and Korean fonts, and for
/// other non-embedded fonts of a family the system has.
pub(crate) fn resolver(base: FontResolverFn) -> FontResolverFn {
    Arc::new(move |query| {
        // A CID font of the Identity collection by its name: no language says more.
        if let FontQuery::Fallback(f) = query
            && let Some(found) = if language(f).is_some() { cjk(f) } else { by_name(f) }
        {
            return Some(found);
        }
        base(query)
    })
}

/// The families a non-embedded font's names may stand for, most likely first: its descriptor's
/// `/FontFamily`, then its PostScript name before a style (`Verdana-Bold`, `Verdana,Bold`), then
/// that without a style or vendor suffix run into it (`VerdanaBold`, `ArialNarrowMT`).
fn families(f: &FallbackFontQuery) -> Vec<String> {
    let mut out: Vec<String> = f.font_family.iter().cloned().collect();
    if let Some(name) = &f.post_script_name {
        let mut base = name.split([',', '-']).next().unwrap_or_default();
        out.push(base.to_string());
        while let Some(rest) = ["Bold", "Italic", "Oblique", "Regular", "MT", "PS"].iter().find_map(|s| base.strip_suffix(s).filter(|r| !r.is_empty())) {
            base = rest;
        }
        out.push(base.to_string());
    }
    out.dedup();
    out
}

/// Strip trailing PostScript/Monotype vendor suffixes (`MT`, `PS`) only, leaving
/// distinct family qualifiers (such as `Black` or `Narrow`) untouched.
fn strip_vendor_suffix(mut name: &str) -> &str {
    while let Some(rest) = ["MT", "PS"].iter().find_map(|s| name.strip_suffix(s).filter(|r| !r.is_empty())) {
        name = rest;
    }
    name
}

fn by_name(f: &FallbackFontQuery) -> Option<(FontData, u32)> {
    let bold = f.is_bold || f.font_weight >= 600;
    let italic = f.is_italic || f.post_script_name.as_deref().is_some_and(|n| n.contains("Oblique"));
    let families = families(f);
    // Resolve each requested family fully (filename, SFNT `name` index, then the
    // full fontique collection for activated or non-standard paths) before trying
    // a later candidate or metric twin, so a font whose filename differs from its
    // family name (e.g. `times.ttf`, `ariblk.ttf`) is never shadowed. When a
    // candidate differs from another in `families` solely by a trailing `MT`/`PS`
    // vendor suffix (e.g. `ArialMT` -> `Arial`, `TimesNewRomanPSMT` ->
    // `TimesNewRoman`), also probe the stripped form at the same tier so it hits
    // without triggering a full-directory scan or waking the OS font daemon.
    for family in families.iter().map(String::as_str) {
        if let Some(found) = named_by_filename(family, bold, italic) {
            return Some(found);
        }
        let stripped = strip_vendor_suffix(family);
        let check_stripped = stripped != family && families.iter().any(|c| c == stripped);
        if check_stripped
            && let Some(found) = named_by_filename(stripped, bold, italic)
        {
            return Some(found);
        }
        if let Some(found) = named_by_sfnt_index(family, bold, italic) {
            return Some(found);
        }
        if check_stripped
            && let Some(found) = named_by_sfnt_index(stripped, bold, italic)
        {
            return Some(found);
        }
        if let Some(found) = named_full(family, bold, italic) {
            return Some(found);
        }
    }
    for twin in families.iter().flat_map(|family| metric_twins(family).iter().copied()) {
        if let Some(found) = named(twin, bold, italic) {
            return Some(found);
        }
    }
    None
}

/// Families made to the metrics of the ones PDFs most often name without embedding, which Linux
/// systems have in their place (fontconfig's substitutes): a non-embedded CID font named Arial
/// drew its Cyrillic as nothing there (pdf.js's issue2840.pdf), the standard font having none.
fn metric_twins(family: &str) -> &'static [&'static str] {
    let key: String = family_key(family).collect();
    match key.as_str() {
        "arial" | "helvetica" => &["Liberation Sans", "Arimo"],
        "timesnewroman" | "times" => &["Liberation Serif", "Tinos"],
        "couriernew" | "courier" => &["Liberation Mono", "Cousine"],
        _ => &[],
    }
}

/// The language a CID collection is written in, and a character its fonts must have.
fn language(f: &FallbackFontQuery) -> Option<(&'static str, char)> {
    // Patched: a simple font whose name is GBK-encoded Chinese (e.g. 宋体), with no CID
    // collection, still needs the system's Simplified Chinese font to draw its text.
    if f.gbk_name {
        return Some(("zh-CN", '中'));
    }
    Some(match f.character_collection.as_ref()?.family {
        CidFamily::AdobeJapan1 => ("ja", 'あ'),
        CidFamily::AdobeGB1 => ("zh-CN", '中'),
        CidFamily::AdobeCNS1 => ("zh-TW", '體'),
        CidFamily::AdobeKorea1 => ("ko", '한'),
        _ => return None,
    })
}

/// Names of CJK serif designs (Mincho, Song, Ming, Myeongjo, Batang), as against Gothic and Hei,
/// in a family's or a PDF font's name (KozMinPr6N, Ryumin, STSong, MSung), as Poppler reads them.
fn serif_name(name: &str) -> bool {
    let f = name.to_ascii_lowercase();
    ["serif", "mincho", "minpr", "heiseimin", "ryumin", "song", "ming", "sung", "simsun", "myeong", "myungjo", "batang", "明朝", "宋"].iter().any(|n| f.contains(n)) && !f.contains("sans")
}

/// Whether a family name inside a multi-region CJK `.ttc` (such as `NotoSansCJK-Regular.ttc`
/// or `STHeiti`) matches the requested BCP 47 language tag's regional glyph variant.
fn cjk_lang_matches(name: &str, lang: &str) -> bool {
    let tokens: &[&str] = match lang {
        "ja" => &["jp", "hiragino", "mincho", "gothic", "meiryo", "yu", "ipa", "ヒラギノ"],
        "zh-CN" => &["sc", "gb", "simsun", "simhei", "yahei", "songti sc", "heiti sc"],
        "zh-TW" => &["tc", "mingliu", "jhenghei", "songti tc", "heiti tc"],
        "ko" => &["kr", "myungjo", "batang", "malgun", "gulim", "sd gothic", "applegothic"],
        _ => return false,
    };
    let lower = name.to_ascii_lowercase();
    tokens.iter().any(|&t| {
        if t.len() <= 2 {
            lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == t)
        } else {
            lower.contains(t)
        }
    })
}

fn system() -> &'static Mutex<System> {
    SYSTEM.get_or_init(|| Mutex::new(System { collection: Collection::new(CollectionOptions { shared: false, system_fonts: true }), sources: SourceCache::default(), chosen: HashMap::new(), families: None, named: HashMap::new() }))
}

fn fast() -> &'static Mutex<FastFonts> {
    FAST.get_or_init(|| {
        let mut files = Vec::new();
        for (dir, max_depth) in font_dirs() {
            let start = files.len();
            collect_font_files(&dir, max_depth, 0, &mut files);
            // Keep directory priority order while making order within each directory
            // deterministic regardless of filesystem `readdir` ordering.
            files[start..].sort_by(|a, b| a.path.cmp(&b.path));
        }
        Mutex::new(FastFonts {
            files,
            collection: Collection::new(CollectionOptions { shared: false, system_fonts: false }),
            sources: SourceCache::default(),
            loaded: HashMap::new(),
            family_index: None,
            named: HashMap::new(),
            cjk: HashMap::new(),
        })
    })
}


fn font_dirs() -> Vec<(PathBuf, u32)> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        dirs.push((PathBuf::from("/System/Library/Fonts"), 4));
        dirs.push((PathBuf::from("/Library/Fonts"), 4));
        dirs.push((PathBuf::from("/Network/Library/Fonts"), 4));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push((PathBuf::from(home).join("Library/Fonts"), 4));
        }
        if let Ok(entries) = std::fs::read_dir("/System/Library/AssetsV2") {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir())
                    && entry.file_name().to_str().is_some_and(|n| n.starts_with("com_apple_MobileAsset_Font"))
                {
                    dirs.push((entry.path(), 4));
                }
            }
        }
    }
    #[cfg(target_os = "ios")]
    {
        dirs.push((PathBuf::from("/System/Library/Fonts"), 4));
    }
    #[cfg(target_os = "android")]
    {
        dirs.push((PathBuf::from("/system/fonts"), 2));
        dirs.push((PathBuf::from("/product/fonts"), 2));
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        dirs.push((PathBuf::from("/usr/share/fonts"), 6));
        dirs.push((PathBuf::from("/usr/local/share/fonts"), 6));
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            dirs.push((PathBuf::from(xdg).join("fonts"), 6));
        } else if let Some(home) = std::env::var_os("HOME") {
            dirs.push((PathBuf::from(home).join(".local/share/fonts"), 6));
        }
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push((PathBuf::from(home).join(".fonts"), 6));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        dirs.push((windir.join("Fonts"), 2));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push((PathBuf::from(local).join(r"Microsoft\Windows\Fonts"), 2));
        }
    }
    dirs
}

fn collect_font_files(dir: &Path, max_depth: u32, depth: u32, out: &mut Vec<FontFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if depth < max_depth {
                collect_font_files(&path, max_depth, depth + 1, out);
            }
            continue;
        }
        if !ft.is_file() && !ft.is_symlink() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc") {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let stem_key: String = family_key(stem).collect();
        let name_nfc: String = file_name.nfc().collect::<String>().to_lowercase();
        out.push(FontFile { stem_key, name_nfc, path });
    }
}

/// Whether `rest` (the normalized filename stem after a family key) consists
/// solely of standard weight/slant/vendor suffixes, avoiding loading unrelated
/// sibling families such as `Arial Unicode.ttf` or `Arial Narrow.ttf` when
/// looking up `Arial`.
fn is_style_suffix(mut rest: &str) -> bool {
    const TOKENS: &[&str] = &[
        "bolditalic", "boldoblique", "extrabold", "ultrabold", "extralight", "ultralight",
        "semibold", "demibold", "regular", "oblique", "italic", "medium", "normal", "roman",
        "light", "black", "heavy", "bold", "book", "thin", "bd", "bi", "it", "ob", "rg", "mt",
        "ps", "b", "i", "r", "z",
    ];
    while !rest.is_empty() {
        let Some(next) = TOKENS.iter().find_map(|t| rest.strip_prefix(t)) else {
            return false;
        };
        rest = next;
    }
    true
}

/// Map a font file read-only (matching `fontique`'s own `SourceCache` and
/// `Document::open`) so multi-tens-of-megabyte CJK collections (e.g. 50–64 MB
/// `.ttc` files) are not copied into the heap; fall back to `fs::read` if
/// mapping fails.
fn load_font_blob(path: &Path) -> Option<Blob<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(file) = std::fs::File::open(path) {
        // SAFETY: read-only mapping of an installed system font file, matching
        // `fontique::source_cache::load_blob` and `Document::open`.
        #[allow(unsafe_code)]
        if let Ok(mapped) = unsafe { memmap2::Mmap::map(&file) } {
            return Some(Blob::new(Arc::new(mapped)));
        }
    }
    std::fs::read(path).ok().map(|bytes| Blob::new(Arc::new(bytes)))
}

impl FastFonts {
    fn register(&mut self, idx: usize) -> Vec<FamilyId> {
        let path = &self.files[idx].path;
        if let Some(ids) = self.loaded.get(path) {
            return ids.clone();
        }
        let path = path.clone();
        let ids = match load_font_blob(&path) {
            Some(blob) => self
                .collection
                .register_fonts(blob, None)
                .into_iter()
                .map(|(id, _)| id)
                .collect(),
            None => Vec::new(),
        };
        self.loaded.insert(path, ids.clone());
        ids
    }

    fn query_family(&mut self, key: &str, bold: bool, italic: bool) -> Option<(FontData, u32)> {
        query_named(&mut self.collection, &mut self.sources, key, bold, italic)
    }

    fn ensure_family_index(&mut self) {
        if self.family_index.is_some() {
            return;
        }
        let files = &self.files;
        let workers = if cfg!(all(feature = "threads", not(target_arch = "wasm32"))) && files.len() >= 32 {
            std::thread::available_parallelism().map_or(1, usize::from).min(8)
        } else {
            1
        };
        let mut index: HashMap<String, Vec<usize>> = HashMap::new();
        if workers <= 1 {
            for (i, f) in files.iter().enumerate() {
                for name in sfnt_family_keys(&f.path) {
                    index.entry(name).or_default().push(i);
                }
            }
        } else {
            let chunk = files.len().div_ceil(workers);
            let mut parts: Vec<Vec<(String, usize)>> = Vec::with_capacity(workers);
            crate::par::scope(|s| {
                let mut handles = Vec::with_capacity(workers);
                for (ci, slice) in files.chunks(chunk).enumerate() {
                    let base = ci * chunk;
                    handles.push(s.spawn(move || {
                        let mut local = Vec::new();
                        for (j, f) in slice.iter().enumerate() {
                            for name in sfnt_family_keys(&f.path) {
                                local.push((name, base + j));
                            }
                        }
                        local
                    }));
                }
                for h in handles {
                    if let Ok(local) = h.join() {
                        parts.push(local);
                    }
                }
            });
            for part in parts {
                for (name, idx) in part {
                    index.entry(name).or_default().push(idx);
                }
            }
        }
        self.family_index = Some(index);
    }
}

/// Read only the SFNT/TTC headers and `name` table(s) of `path` and return the
/// normalized family names (`nameID` 1 and 16) declared by its faces.
fn sfnt_family_keys(path: &Path) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut head = [0u8; 12];
    if file.read_exact(&mut head).is_err() {
        return Vec::new();
    }
    let offsets: Vec<u64> = if &head[..4] == b"ttcf" {
        let count = u32::from_be_bytes([head[8], head[9], head[10], head[11]]).min(256) as usize;
        let mut buf = vec![0u8; count * 4];
        if file.read_exact(&mut buf).is_err() {
            return Vec::new();
        }
        buf.as_chunks::<4>().0.iter().map(|b| u64::from(u32::from_be_bytes(*b))).collect()
    } else if matches!(&head[..4], b"\x00\x01\x00\x00" | b"OTTO" | b"true" | b"typ1") {
        vec![0]
    } else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_tables = Vec::new();
    for offset in offsets {
        let mut sfnt = [0u8; 12];
        if offset == 0 {
            sfnt = head;
        } else if file.seek(SeekFrom::Start(offset)).is_err() || file.read_exact(&mut sfnt).is_err() {
            continue;
        }
        let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]).min(128) as usize;
        let mut dir = vec![0u8; num_tables * 16];
        if file.read_exact(&mut dir).is_err() {
            continue;
        }
        for rec in dir.as_chunks::<16>().0 {
            if &rec[..4] != b"name" {
                continue;
            }
            let tbl_off = u64::from(u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]));
            let tbl_len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
            if !(6..=(4 << 20)).contains(&tbl_len) || seen_tables.contains(&(tbl_off, tbl_len)) {
                break;
            }
            seen_tables.push((tbl_off, tbl_len));
            let mut tbl = vec![0u8; tbl_len];
            if file.seek(SeekFrom::Start(tbl_off)).is_err() || file.read_exact(&mut tbl).is_err() {
                break;
            }
            parse_name_table_families(&tbl, &mut out);
            break;
        }
    }
    out.sort();
    out.dedup();
    out
}

fn parse_name_table_families(tbl: &[u8], out: &mut Vec<String>) {
    let count = u16::from_be_bytes([tbl[2], tbl[3]]) as usize;
    let storage = u16::from_be_bytes([tbl[4], tbl[5]]) as usize;
    let Some(records) = tbl.get(6..6 + count.saturating_mul(12)) else {
        return;
    };
    for rec in records.as_chunks::<12>().0 {
        let platform = u16::from_be_bytes([rec[0], rec[1]]);
        let name_id = u16::from_be_bytes([rec[6], rec[7]]);
        if name_id != 1 && name_id != 16 {
            continue;
        }
        let len = u16::from_be_bytes([rec[8], rec[9]]) as usize;
        let off = u16::from_be_bytes([rec[10], rec[11]]) as usize;
        let Some(start) = storage.checked_add(off) else {
            continue;
        };
        let Some(bytes) = tbl.get(start..start.saturating_add(len)) else {
            continue;
        };
        let key: String = match platform {
            0 | 3 => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .filter_map(|b| char::from_u32(u32::from(u16::from_be_bytes(*b))))
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_lowercase())
                .collect(),
            1 => bytes
                .iter()
                .copied()
                .filter(u8::is_ascii_alphanumeric)
                .map(|b| (b as char).to_ascii_lowercase())
                .collect(),
            _ => continue,
        };
        if !key.is_empty() {
            out.push(key);
        }
    }
}

fn query_named(
    collection: &mut Collection,
    sources: &mut SourceCache,
    key: &str,
    bold: bool,
    italic: bool,
) -> Option<(FontData, u32)> {
    let same = |n: &str| family_key(n).eq(key.chars());
    let mut ids: Vec<_> = collection.family_ids().collect();
    ids.retain(|id| collection.family_name(*id).is_some_and(same));
    if ids.is_empty() {
        return None;
    }
    let mut query = collection.query(sources);
    query.set_families(ids.into_iter().map(QueryFamily::Id));
    let style = if italic { FontStyle::Italic } else { FontStyle::Normal };
    query.set_attributes(Attributes::new(FontWidth::NORMAL, style, if bold { FontWeight::BOLD } else { FontWeight::NORMAL }));
    let mut found = None;
    query.matches_with(|font| {
        found = Some((Arc::new(font.blob.clone()) as FontData, font.index));
        QueryStatus::Stop
    });
    found
}

fn named_by_filename(family: &str, bold: bool, italic: bool) -> Option<(FontData, u32)> {
    let key: String = family_key(family).collect();
    if key.is_empty() {
        return None;
    }
    let mut f = fast().lock().unwrap_or_else(|e| e.into_inner());
    let cache_key = (key.clone(), bold, italic);
    if let Some(found) = f.named.get(&cache_key) {
        return found.clone();
    }
    let matches: Vec<usize> = f
        .files
        .iter()
        .enumerate()
        .filter_map(|(i, file)| file.stem_key.strip_prefix(&key).filter(|rest| is_style_suffix(rest)).map(|_| i))
        .collect();
    if matches.is_empty() {
        return None;
    }
    // Prefer loading only the exact-style file first when possible; if it does
    // not yield an exact weight/slant match, register the remaining siblings so
    // fontique chooses the nearest face identically to a full scan.
    let mut exact_first = matches.clone();
    exact_first.sort_by_key(|&i| {
        let rest = &f.files[i].stem_key[key.len()..];
        let has_b = rest.contains("bold") || matches!(rest, "bd" | "bi" | "b" | "z");
        let has_i = rest.contains("italic") || rest.contains("oblique") || matches!(rest, "bi" | "it" | "ob" | "i" | "z");
        (has_b != bold || has_i != italic, rest.len())
    });
    let want_style = if italic { FontStyle::Italic } else { FontStyle::Normal };
    let want_weight = if bold { FontWeight::BOLD } else { FontWeight::NORMAL };
    for (pos, &idx) in exact_first.iter().enumerate() {
        f.register(idx);
        if pos == 0 {
            let FastFonts { collection, sources, named, .. } = &mut *f;
            if let Some(found) = query_exact_named(collection, sources, &key, want_style, want_weight) {
                named.insert(cache_key, Some(found.clone()));
                return Some(found);
            }
        }
    }
    {
        let FastFonts { collection, sources, named, .. } = &mut *f;
        if let Some(found) = query_exact_named(collection, sources, &key, want_style, want_weight) {
            named.insert(cache_key, Some(found.clone()));
            return Some(found);
        }
    }
    // No exact face matched by filename: the family's other files may carry
    // non-standard style suffixes (e.g. `Demi`, `BdIta`), so register them via
    // the SFNT `name` index before picking the nearest face.
    f.ensure_family_index();
    for idx in f.family_index.as_ref().and_then(|m| m.get(&key)).cloned().unwrap_or_default() {
        f.register(idx);
    }
    let found = f.query_family(&key, bold, italic);
    if found.is_some() {
        f.named.insert(cache_key, found.clone());
    }
    found
}

fn query_exact_named(
    collection: &mut Collection,
    sources: &mut SourceCache,
    key: &str,
    want_style: FontStyle,
    want_weight: FontWeight,
) -> Option<(FontData, u32)> {
    let same = |n: &str| family_key(n).eq(key.chars());
    let mut ids: Vec<_> = collection.family_ids().collect();
    ids.retain(|id| collection.family_name(*id).is_some_and(same));
    if ids.is_empty() {
        return None;
    }
    let has_exact = ids.iter().any(|&id| {
        collection.family(id).is_some_and(|info| {
            info.fonts().iter().any(|fi| {
                fi.width() == FontWidth::NORMAL && fi.style() == want_style && fi.weight() == want_weight
            })
        })
    });
    if !has_exact {
        return None;
    }
    let mut query = collection.query(sources);
    query.set_families(ids.into_iter().map(QueryFamily::Id));
    query.set_attributes(Attributes::new(FontWidth::NORMAL, want_style, want_weight));
    let mut found = None;
    query.matches_with(|font| {
        found = Some((Arc::new(font.blob.clone()) as FontData, font.index));
        QueryStatus::Stop
    });
    found
}

fn named_by_sfnt_index(family: &str, bold: bool, italic: bool) -> Option<(FontData, u32)> {
    let key: String = family_key(family).collect();
    if key.is_empty() {
        return None;
    }
    let mut f = fast().lock().unwrap_or_else(|e| e.into_inner());
    let cache_key = (key.clone(), bold, italic);
    if let Some(found) = f.named.get(&cache_key) {
        return found.clone();
    }
    f.ensure_family_index();
    let indices = f.family_index.as_ref().and_then(|m| m.get(&key)).cloned().unwrap_or_default();
    for idx in indices {
        f.register(idx);
    }
    let found = f.query_family(&key, bold, italic);
    if found.is_some() {
        f.named.insert(cache_key, found.clone());
    }
    found
}

/// Standard OS CJK font filename prefixes (NFC, lowercase) ordered by language,
/// serif/sans design and weight. Each candidate is verified to contain `probe`
/// in its charmap before being returned; otherwise `cjk` falls back to fontique.
fn cjk_filename_prefixes(lang: &str, serif: bool, bold: bool) -> &'static [&'static str] {
    match (lang, serif, bold) {
        ("ja", true, _) => &[
            "ヒラギノ明朝", "hiragino mincho", "yumin", "msmincho", "notoserifcjk", "notoserifjp",
            "ipamincho", "ヒラギノ角ゴシック w3", "notosanscjk",
        ],
        ("ja", false, true) => &[
            "ヒラギノ角ゴシック w6", "ヒラギノ角ゴシック w7", "ヒラギノ角ゴシック w3",
            "hiragino sans", "yugoth", "msgothic", "meiryo", "notosanscjk", "notosansjp",
            "ipagothic", "droidsansfallback",
        ],
        ("ja", false, false) => &[
            "ヒラギノ角ゴシック w4", "ヒラギノ角ゴシック w3", "ヒラギノ角ゴシック w6",
            "hiragino sans", "yugoth", "msgothic", "meiryo", "notosanscjk", "notosansjp",
            "ipagothic", "droidsansfallback",
        ],
        ("zh-CN", true, _) => &[
            "songti", "stsong", "simsun", "notoserifcjk", "notoserifsc", "stheiti light",
            "stheiti", "hiragino sans gb", "notosanscjk",
        ],
        ("zh-CN", false, true) => &[
            "stheiti medium", "stheiti", "hiragino sans gb", "msyh", "simhei", "notosanscjk",
            "notosanssc", "droidsansfallback",
        ],
        ("zh-CN", false, false) => &[
            "stheiti light", "stheiti", "hiragino sans gb", "msyh", "simhei", "notosanscjk",
            "notosanssc", "droidsansfallback",
        ],
        ("zh-TW", true, _) => &[
            "songti", "mingliu", "notoserifcjk", "notoseriftc", "stheiti light", "stheiti",
            "notosanscjk",
        ],
        ("zh-TW", false, true) => &[
            "stheiti medium", "stheiti", "msjh", "notosanscjk", "notosanstc", "hiragino sans gb",
            "droidsansfallback",
        ],
        ("zh-TW", false, false) => &[
            "stheiti light", "stheiti", "msjh", "notosanscjk", "notosanstc", "hiragino sans gb",
            "droidsansfallback",
        ],
        ("ko", true, _) => &[
            "applemyungjo", "batang", "notoserifcjk", "notoserifkr", "applesdgothicneo",
            "notosanscjk",
        ],
        ("ko", false, _) => &[
            "applesdgothicneo", "applegothic", "malgun", "gulim", "notosanscjk", "notosanskr",
            "droidsansfallback",
        ],
        _ => &[],
    }
}

fn cjk_fast(key: Key, probe: char) -> Option<(FontData, u32)> {
    let (lang, serif, bold, italic) = key;
    let mut f = fast().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = f.cjk.get(&key) {
        return found.clone();
    }
    let style = if italic { FontStyle::Italic } else { FontStyle::Normal };
    let attrs = Attributes::new(FontWidth::NORMAL, style, if bold { FontWeight::BOLD } else { FontWeight::NORMAL });
    for &prefix in cjk_filename_prefixes(lang, serif, bold) {
        let matches: Vec<usize> = f
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, file)| file.name_nfc.starts_with(prefix).then_some(i))
            .collect();
        if matches.is_empty() {
            continue;
        }
        let mut ids = Vec::new();
        for idx in matches {
            for id in f.register(idx) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let FastFonts { collection, sources, cjk, .. } = &mut *f;
        ids.retain(|id| !collection.family_name(*id).is_some_and(|n| n.contains("LastResort")));
        ids.sort_by_key(|id| {
            let name = collection.family_name(*id).unwrap_or_default();
            let is_mono = name.to_ascii_lowercase().contains("mono");
            (serif_name(name) != serif, !cjk_lang_matches(name, lang), is_mono)
        });
        let mut found = None;
        {
            let mut query = collection.query(sources);
            query.set_families(ids.into_iter().map(QueryFamily::Id));
            query.set_attributes(attrs);
            query.matches_with(|font| {
                if font.charmap().is_some_and(|c| c.map(probe).is_some()) {
                    found = Some((Arc::new(font.blob.clone()) as FontData, font.index));
                    QueryStatus::Stop
                } else {
                    QueryStatus::Continue
                }
            });
        }
        if found.is_some() {
            cjk.insert(key, found.clone());
            return found;
        }
    }
    None
}

/// A regular face of the system's fonts that has `c`: of the fallback families for its script
/// (`script`, ISO 15924: `Arab`, `Hani`), with `lang` (BCP 47) choosing among Han's, else of the
/// sans-serif ones, else of any family (Android's CJK family is listed by a PostScript name
/// fontique doesn't match, so it's no script's fallback there). Never Apple's LastResort, whose
/// placeholder glyphs "have" every character.
pub(crate) fn covering(c: char, script: [u8; 4], lang: Option<&str>) -> Option<(FontData, u32)> {
    let mut s = system().lock().unwrap_or_else(|e| e.into_inner());
    let System { collection, sources, .. } = &mut *s;
    let lang = lang.and_then(|l| Language::parse(l).ok());
    let mut families: Vec<_> = collection.fallback_families(FallbackKey::new(Script::from_bytes(script), lang.as_ref())).collect();
    families.extend(collection.generic_families(GenericFamily::SansSerif));
    let all: Vec<_> = collection.family_ids().collect();
    for mut families in [families, all] {
        families.retain(|id| !collection.family_name(*id).is_some_and(|n| n.contains("LastResort")));
        let mut query = collection.query(sources);
        query.set_families(families.into_iter().map(QueryFamily::Id));
        query.set_attributes(Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL));
        let mut found = None;
        query.matches_with(|font| {
            if font.charmap().is_some_and(|m| m.map(c).is_some()) {
                found = Some((Arc::new(font.blob.clone()) as FontData, font.index));
                QueryStatus::Stop
            } else {
                QueryStatus::Continue
            }
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

fn family_key(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase())
}

/// The installed family's display name, excluding internal families and placeholder glyphs.
pub(crate) fn canonical_family(family: &str) -> Option<String> {
    let key: String = family_key(family).collect();
    if key.is_empty() || family.starts_with('.') || key == "lastresort" {
        return None;
    }
    let mut s = system().lock().unwrap_or_else(|e| e.into_inner());
    let System { collection, families, .. } = &mut *s;
    let names = families.get_or_insert_with(|| {
        let mut names = HashMap::new();
        let ids: Vec<_> = collection.family_ids().collect();
        for id in ids {
            if let Some(name) = collection.family_name(id)
                && !name.starts_with('.')
                && !name.contains("LastResort")
            {
                names.entry(family_key(name).collect::<String>()).or_insert_with(|| name.to_owned());
            }
        }
        names
    });
    names.get(&key).cloned()
}

/// The face of the system's family named `family` (compared by its letters and digits, case
/// aside: "TimesNewRoman" is Times New Roman) nearest that weight and slant; none when the system
/// has no such family. The family list is read once; each answer is kept.
pub(crate) fn named(family: &str, bold: bool, italic: bool) -> Option<(FontData, u32)> {
    // Always consult `FAST` first so lookups stay deterministic even after
    // `covering` or `canonical_family` initializes the full `SYSTEM` collection.
    if let Some(found) = named_by_filename(family, bold, italic) {
        return Some(found);
    }
    if let Some(found) = named_by_sfnt_index(family, bold, italic) {
        return Some(found);
    }
    named_full(family, bold, italic)
}

fn named_full(family: &str, bold: bool, italic: bool) -> Option<(FontData, u32)> {
    let key: String = family_key(family).collect();
    if key.is_empty() {
        return None;
    }
    let mut s = system().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = s.named.get(&(key.clone(), bold, italic)) {
        return found.clone();
    }
    let System { collection, sources, named, .. } = &mut *s;
    let found = query_named(collection, sources, &key, bold, italic);
    named.insert((key, bold, italic), found.clone());
    found
}

fn cjk(f: &FallbackFontQuery) -> Option<(FontData, u32)> {
    let (lang, probe) = language(f)?;
    let bold = f.is_bold || f.font_weight >= 600;
    let serif = f.is_serif || [&f.post_script_name, &f.font_name, &f.font_family].iter().any(|n| n.as_deref().is_some_and(serif_name));
    let key = (lang, serif, bold, f.is_italic);
    if let Some(found) = cjk_fast(key, probe) {
        return Some(found);
    }
    let mut s = system().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = s.chosen.get(&key) {
        return found.clone();
    }
    let System { collection, sources, chosen, .. } = &mut *s;
    let fallback = FallbackKey::new(Script::from_bytes(*b"Hani"), Language::parse(lang).ok().as_ref());
    let preferred: Vec<_> = collection.fallback_families(fallback).collect();
    let all: Vec<_> = collection.family_ids().collect();
    let style = if f.is_italic { FontStyle::Italic } else { FontStyle::Normal };
    let attrs = Attributes::new(FontWidth::NORMAL, style, if bold { FontWeight::BOLD } else { FontWeight::NORMAL });
    let mut found = None;
    for mut families in [preferred, all] {
        families.retain(|id| !collection.family_name(*id).is_some_and(|n| n.contains("LastResort")));
        // The flags' design first: serif families for a serif font, the others otherwise.
        families.sort_by_key(|id| collection.family_name(*id).is_some_and(serif_name) != serif);
        let mut query = collection.query(sources);
        query.set_families(families.into_iter().map(QueryFamily::Id));
        query.set_attributes(attrs);
        query.matches_with(|font| {
            if font.charmap().is_some_and(|c| c.map(probe).is_some()) {
                found = Some((Arc::new(font.blob.clone()) as FontData, font.index));
                QueryStatus::Stop
            } else {
                QueryStatus::Continue
            }
        });
        if found.is_some() {
            break;
        }
    }
    chosen.insert(key, found.clone());
    found
}