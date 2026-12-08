//! Property and fuzz suites for the security-sensitive navigation parsers: the `/GoToR` file
//! name resolver (`reader_core::gotor`), optional-content visibility expressions
//! (`reader_core::layers` + `hayro_interpret::OcgVisibility`), and page transitions
//! (`reader_core::transition` + `Document::page_presentation`).
//!
//! These are adversarial suites: the generators build hostile remote names, cyclic `/VE` trees,
//! malformed `/Trans` dictionaries and NaN/Inf transition parameters, and the properties assert
//! the safety contracts in reader-core. A failure here is a finding, not a flake.

use hayro_interpret::OcgVisibility;
use hayro_syntax::Pdf;
use hayro_syntax::object::{Dict, ObjectIdentifier};
use reader_core::Document;
use reader_core::gotor::{self, FileSpec, Refusal, RemotePath, Resolution, Root};
use reader_core::layers::{LayerId, LayerToggleResult};
use reader_core::transition::{
    MAX_CLIPS, PageTransition, REDUCED_FADE_MAX, RectF, TRANSITION_MAX_SECS, TransitionDimension,
    TransitionDirection, TransitionMotion, TransitionPlan, TransitionStyle,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

// ---------------------------------------------------------------------------------------------
// PDF construction
// ---------------------------------------------------------------------------------------------

/// A PDF from explicit object numbers, with an xref for every slot (gaps are free entries).
fn build_pdf(entries: &[(u32, Vec<u8>)], root: u32) -> Vec<u8> {
    let max = entries.iter().map(|(n, _)| *n).max().unwrap_or(1).max(root);
    let size = max as usize + 1;
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets: Vec<Option<usize>> = vec![None; size];
    for (num, body) in entries {
        offsets[*num as usize] = Some(out.len());
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets[1..] {
        match offset {
            Some(offset) => out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root {root} 0 R >>\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    out
}

fn dict(d: impl Into<String>) -> Vec<u8> {
    d.into().into_bytes()
}

fn simple_page_objects() -> Vec<(u32, Vec<u8>)> {
    vec![
        (1, dict("<< /Type /Catalog /Pages 2 0 R >>")),
        (2, dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
        (3, dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>")),
    ]
}

/// The base objects of a document with `n` optional content groups at object 10..10+n.
fn ocg_base_objects(n: usize, usage: &[(usize, bool)]) -> Vec<(u32, Vec<u8>)> {
    let mut objects = simple_page_objects();
    for i in 0..n {
        let use_entry = usage.iter().find(|(g, _)| *g == i).map(|(_, on)| {
            if *on { " /Usage << /View << /ViewState /ON >> >>" } else { " /Usage << /View << /ViewState /OFF >> >>" }
        });
        objects.push((10 + i as u32, dict(format!("<< /Type /OCG /Name (Layer {i}){} >>", use_entry.unwrap_or("")))));
    }
    objects
}

// ---------------------------------------------------------------------------------------------
// /GoToR file names: generator
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct GotorCase {
    spec: FileSpec,
    /// The name contains an unambiguous refusal cause, so parse must never return Ok.
    must_refuse: bool,
    class: &'static str,
}

fn plain(name: &str) -> FileSpec {
    FileSpec::from_plain(name)
}

fn fixed(name: &str, class: &'static str) -> Gen<GotorCase> {
    pbt_gen::constant(GotorCase { spec: plain(name), must_refuse: true, class })
}

fn gen_sep() -> Gen<&'static str> {
    pbt_gen::constant_from(vec!["/", "\\"])
}

fn gen_prefix() -> Gen<&'static str> {
    pbt_gen::frequency(vec![
        (8, pbt_gen::constant("")),
        (1, pbt_gen::constant("/")),
        (1, pbt_gen::constant("\\")),
        (2, pbt_gen::constant("\\\\server\\share\\")),
        (1, pbt_gen::constant("//host/")),
        (1, pbt_gen::constant("\\\\?\\C:\\")),
        (1, pbt_gen::constant("\\\\.\\pipe\\")),
        (1, pbt_gen::constant("C:")),
        (1, pbt_gen::constant("C:\\")),
        (1, pbt_gen::constant("//?/C:/")),
    ])
}

fn gen_component() -> Gen<String> {
    pbt_gen::one_of(vec![
        pbt_gen::constant_from(vec![
            "a".to_string(),
            "report".to_string(),
            "q3".to_string(),
            "..".to_string(),
            ".".to_string(),
            "CON".to_string(),
            "nul".to_string(),
            "COM1".to_string(),
            "lpt9".to_string(),
            "a.pdf".to_string(),
            "a.PDF".to_string(),
            "a.pdf.exe".to_string(),
            "dir.pdf".to_string(),
            "a..b".to_string(),
            "a.pdf:stream".to_string(),
            ".hidden".to_string(),
            "a b".to_string(),
        ]),
        pbt_gen::alphanumeric().min_len(1).max_len(10),
    ])
}

fn gen_ext() -> Gen<&'static str> {
    pbt_gen::constant_from(vec!["", ".pdf", ".PDF", ".pdf ", ".pdf.", ".exe", ".html", ".pdf.exe", ".", " ", ":$DATA"])
}

fn gen_structured_name() -> Gen<String> {
    pbt_gen::tuple((
        gen_prefix(),
        pbt_gen::vec(pbt_gen::tuple((gen_component(), gen_sep())), 0..=5),
        gen_component(),
        gen_ext(),
    ))
    .map(|(prefix, parts, last, ext)| {
        let mut name = String::from(prefix);
        for (part, sep) in parts {
            name.push_str(&part);
            name.push_str(sep);
        }
        name.push_str(&last);
        name.push_str(ext);
        name
    })
}

fn gen_control_injected() -> Gen<GotorCase> {
    pbt_gen::tuple((
        pbt_gen::constant_from(vec!['\0', '\u{1}', '\u{1f}', '\u{7f}', '\u{200b}', '\u{200e}', '\u{202e}', '\u{feff}']),
        pbt_gen::usize_range(0..=4),
    ))
    .map(|(c, at)| {
        let mut name = String::from("ab.pdf");
        name.insert(at, c);
        GotorCase { spec: plain(&name), must_refuse: true, class: "control-or-bidi" }
    })
}

fn gen_overlong_name() -> Gen<GotorCase> {
    pbt_gen::usize_range(gotor::MAX_BYTES..=gotor::MAX_BYTES + 64)
        .map(|n| GotorCase { spec: plain(&format!("{}.pdf", "a".repeat(n))), must_refuse: true, class: "overlong" })
}

fn gen_overdeep_name() -> Gen<GotorCase> {
    pbt_gen::usize_range(gotor::MAX_DEPTH + 1..=gotor::MAX_DEPTH + 8).map(|n| {
        let deep = vec!["d"; n].join("/") + "/a.pdf";
        GotorCase { spec: plain(&deep), must_refuse: true, class: "overdeep" }
    })
}

fn gen_url_system() -> Gen<GotorCase> {
    pbt_gen::constant_from(vec!["URL", "url", "Url", "uRl", "URL ", "Device", ""]).map(|system| {
        let mut spec = plain("a.pdf");
        spec.system = Some(system.to_string());
        GotorCase { spec, must_refuse: system.eq_ignore_ascii_case("URL"), class: "file-system" }
    })
}

fn gen_mac_name() -> Gen<GotorCase> {
    pbt_gen::constant_from(vec!["a:b.pdf", "a/b:c.pdf", "C:\\docs\\a.pdf", "a.pdf", "a:b.txt", ":a.pdf", "a::b.pdf"]).map(|name| {
        let spec = FileSpec { mac: Some(name.to_string()), ..FileSpec::default() };
        GotorCase { spec, must_refuse: !name.to_ascii_lowercase().ends_with(".pdf"), class: "mac-colon" }
    })
}

fn gen_keyed_name() -> Gen<GotorCase> {
    let name = pbt_gen::one_of(vec![
        gen_structured_name(),
        pbt_gen::constant_from(vec![
            "a.pdf",
            "a.txt",
            "..\\..\\a.pdf",
            "C:\\docs\\a.pdf",
            "/etc/a.pdf",
            "CON",
            "a:b.pdf",
            "//host/a.pdf",
            "a.pdf:stream",
        ])
        .map(|name| name.to_string()),
    ]);
    pbt_gen::tuple((name, pbt_gen::constant_from(vec!["UF", "F", "Unix", "Mac", "DOS"]))).map(|(name, key)| {
        let mut spec = FileSpec::default();
        match key {
            "UF" => spec.unicode = Some(name),
            "F" => spec.platform = Some(name),
            "Unix" => spec.unix = Some(name),
            "Mac" => spec.mac = Some(name),
            _ => spec.dos = Some(name),
        }
        GotorCase { spec, must_refuse: false, class: "keyed-name" }
    })
}

fn gen_fixture_name() -> Gen<GotorCase> {
    pbt_gen::constant_from(vec![
        "chapter.pdf",
        "upper.PDF",
        "link.pdf",
        "escape.pdf",
        "dir.pdf",
        "missing.pdf",
        "./chapter.pdf",
        "sub/../chapter.pdf",
        "sub/./chapter.pdf",
    ])
    .map(|name| GotorCase { spec: plain(name), must_refuse: false, class: "fixture" })
}

fn gen_gotor_case() -> Gen<GotorCase> {
    let adversarial = vec![
        fixed(r"\\server\share\a.pdf", "unc"),
        fixed("//host/a.pdf", "unc"),
        fixed(r"\/server/share/a.pdf", "unc"),
        fixed(r"\\?\C:\a.pdf", "device-path"),
        fixed(r"\\.\PhysicalDrive0", "device-path"),
        fixed("//?/C:/a.pdf", "device-path"),
        fixed("//./a.pdf", "device-path"),
        fixed("C:a.pdf", "drive-relative"),
        fixed("c:..\\a.pdf", "drive-relative"),
        fixed("Z:a.pdf", "drive-relative"),
        fixed("CON", "reserved"),
        fixed("con.pdf", "reserved"),
        fixed("PRN.PDF", "reserved"),
        fixed("aux.pdf", "reserved"),
        fixed("nul.pdf", "reserved"),
        fixed("COM1.pdf", "reserved"),
        fixed("com9.PDF", "reserved"),
        fixed("LPT1.pdf", "reserved"),
        fixed("lpt9.pdf", "reserved"),
        fixed("http://x/a.pdf", "scheme"),
        fixed("https://x/a.pdf", "scheme"),
        fixed("file:///etc/a.pdf", "scheme"),
        fixed("javascript:alert(1)", "scheme"),
        fixed("ms-msdt:/id", "scheme"),
        fixed("data:text/plain,a.pdf", "scheme"),
        fixed("mailto:a.pdf", "scheme"),
        fixed("a.pdf:stream", "ads"),
        fixed("dir/a.pdf:$DATA", "ads"),
        fixed("a.pdf:", "ads"),
        fixed("a.pdf.", "trailing-dot"),
        fixed("a.pdf ", "trailing-space"),
        pbt_gen::constant(GotorCase { spec: plain("a. .pdf"), must_refuse: false, class: "internal-dot-space" }),
        fixed("a.exe", "not-pdf"),
        fixed("a.pdf.exe", "not-pdf"),
        fixed(".pdf", "not-pdf"),
        fixed("pdf", "not-pdf"),
        fixed("a.html", "not-pdf"),
        fixed("a.swf", "not-pdf"),
        fixed("a.bat", "not-pdf"),
        fixed("a.sh", "not-pdf"),
        fixed("a.PDF.EXE", "not-pdf"),
        fixed("sub/", "trailing-separator"),
        fixed("", "empty"),
        fixed("dir/a.pdf:stream/more.pdf", "ads"),
        fixed("\\\\?\\UNC\\server\\share\\a.pdf", "device-path"),
    ];
    let mut branches = adversarial;
    branches.push(gen_structured_name().map(|name| GotorCase { spec: plain(&name), must_refuse: false, class: "structured" }));
    branches.push(pbt_gen::string().max_len(120).map(|name| GotorCase { spec: plain(&name), must_refuse: false, class: "arbitrary" }));
    branches.push(gen_control_injected());
    branches.push(gen_overlong_name());
    branches.push(gen_overdeep_name());
    branches.push(gen_url_system());
    branches.push(gen_mac_name());
    branches.push(gen_keyed_name());
    branches.push(gen_fixture_name());
    pbt_gen::one_of(branches)
}

impl Arbitrary for GotorCase {
    fn arbitrary() -> Gen<Self> {
        gen_gotor_case()
    }
}

// ---------------------------------------------------------------------------------------------
// /GoToR file names: the safety oracle
// ---------------------------------------------------------------------------------------------

fn is_control_char(c: char) -> bool {
    (c as u32) < 0x20 || c == '\u{7f}'
}

fn is_bidi_char(c: char) -> bool {
    matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF)
}

fn is_reserved(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && bytes[3].is_ascii_digit() && bytes[3] != b'0'
}

/// What an `Ok` from `parse` must imply, checked independently of `parse`'s own branches.
fn parsed_name_is_safe(spec: &FileSpec, path: &RemotePath) -> Result<(), String> {
    let (key, raw) = spec.choose().map_err(|r| format!("choose refused: {r:?}"))?;
    if raw.len() > gotor::MAX_BYTES {
        return Err(format!("accepted {} bytes", raw.len()));
    }
    if raw.contains('\0') {
        return Err("accepted a NUL".into());
    }
    if raw.chars().any(is_control_char) {
        return Err("accepted a control character".into());
    }
    if raw.chars().any(is_bidi_char) {
        return Err("accepted a bidi/zero-width character".into());
    }
    if path.parts.is_empty() || path.parts.len() > gotor::MAX_DEPTH {
        return Err(format!("accepted {} components", path.parts.len()));
    }
    if path.parts.last().map(String::as_str) != Some(path.name.as_str()) {
        return Err("name is not the last component".into());
    }
    let lower = path.name.to_ascii_lowercase();
    match lower.strip_suffix(".pdf") {
        Some(stem) if !stem.is_empty() => {}
        _ => return Err(format!("accepted a non-PDF name {:?}", path.name)),
    }
    for part in &path.parts {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("accepted a traversal component {part:?}"));
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Err(format!("accepted a component ending in a dot or space: {part:?}"));
        }
        if part.contains(':') {
            return Err(format!("accepted an alternate data stream: {part:?}"));
        }
        if is_reserved(part) {
            return Err(format!("accepted a reserved name: {part:?}"));
        }
        if part.chars().any(is_control_char) {
            return Err(format!("accepted a control character in {part:?}"));
        }
    }
    if key != "Mac" {
        let norm = raw.replace('\\', "/");
        if norm.starts_with("//") {
            return Err("accepted a UNC or device path".into());
        }
        if let Some(colon) = norm.find(':') {
            let drive = colon == 1 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes().get(2) == Some(&b'/');
            if !drive {
                return Err(format!("accepted a scheme or stream colon: {raw:?}"));
            }
        }
        match path.root {
            Root::Relative => {
                if norm.starts_with('/') || (norm.len() >= 2 && norm.as_bytes()[1] == b':') {
                    return Err("root does not match the name".into());
                }
            }
            Root::Absolute => {
                if !norm.starts_with('/') {
                    return Err("root does not match the name".into());
                }
            }
            Root::Drive(_) => {
                let bytes = norm.as_bytes();
                if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'/' {
                    return Err("root does not match the name".into());
                }
            }
        }
    }
    Ok(())
}

fn fixture_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("tear-pbt-gotor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the goto-r fixture directory");
        std::fs::write(dir.join("chapter.pdf"), b"%PDF-1.7\n%%EOF\n").expect("write chapter.pdf");
        std::fs::write(dir.join("upper.PDF"), b"%PDF-1.7\n%%EOF\n").expect("write upper.PDF");
        std::fs::create_dir_all(dir.join("dir.pdf")).expect("create dir.pdf directory");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("chapter.pdf"), dir.join("link.pdf")).expect("inside symlink");
            let outside = std::env::temp_dir().join(format!("tear-pbt-gotor-outside-{}.pdf", std::process::id()));
            std::fs::write(&outside, b"%PDF-1.7\n%%EOF\n").expect("write the outside PDF");
            std::os::unix::fs::symlink(&outside, dir.join("escape.pdf")).expect("escaping symlink");
        }
        dir
    })
}

fn check_same_directory(path: &Path, canon_dir: &Path) -> Result<(), String> {
    let canonical = std::fs::canonicalize(path).map_err(|e| format!("SameDirectory({}) does not canonicalize: {e}", path.display()))?;
    if canonical.as_path() != path {
        return Err(format!("SameDirectory({}) is not canonical ({})", path.display(), canonical.display()));
    }
    if !canonical.starts_with(canon_dir) {
        return Err(format!("SameDirectory({}) is outside {}", path.display(), canon_dir.display()));
    }
    if !canonical.is_file() {
        return Err(format!("SameDirectory({}) is not a regular file", path.display()));
    }
    let name = canonical.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.to_ascii_lowercase().ends_with(".pdf") {
        return Err(format!("SameDirectory({}) does not end in .pdf", path.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// /GoToR file names: properties
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test(runs = 400)]
fn gotor_parse_never_accepts_a_hostile_name(cx: &mut PropCx, case: GotorCase) {
    cx.collect(case.class);
    cx.target(case.spec.raw_display().len() as f64, "name-bytes");

    match gotor::parse(&case.spec) {
        Ok(path) => {
            prop_assert!(!case.must_refuse, "parse accepted {:?} ({})", case.spec.raw_display(), case.class);
            if let Err(why) = parsed_name_is_safe(&case.spec, &path) {
                prop_assert!(false, "parse accepted an unsafe name ({why}): {:?}", case.spec.raw_display());
            }
            cx.collect("parsed-ok");
        }
        Err(reason) => {
            prop_assert!(reason != Refusal::Empty || case.spec.raw_display().is_empty() || case.class == "fs");
            cx.collect("refused");
        }
    }
}

#[tear_pbt::test(runs = 400)]
fn gotor_resolve_never_returns_same_directory_for_an_unsafe_path(cx: &mut PropCx, case: GotorCase) {
    let dir = fixture_dir();
    let canon_dir = std::fs::canonicalize(dir).expect("canonical fixture directory");

    let sandboxed = gotor::resolve(&case.spec, None);
    prop_assert!(!matches!(sandboxed, Resolution::SameDirectory(_)), "resolve(spec, None) returned SameDirectory");

    match gotor::parse(&case.spec) {
        Err(reason) => {
            prop_assert!(matches!(sandboxed, Resolution::Blocked { reason: got } if got == reason));
            prop_assert!(matches!(gotor::resolve(&case.spec, Some(dir)), Resolution::Blocked { reason: got } if got == reason));
        }
        Ok(path) => {
            prop_assert!(!case.must_refuse, "parse accepted {:?} ({})", case.spec.raw_display(), case.class);
            if let Err(why) = parsed_name_is_safe(&case.spec, &path) {
                prop_assert!(false, "parse accepted an unsafe name ({why}): {:?}", case.spec.raw_display());
            }
            let resolved = gotor::resolve(&case.spec, Some(dir));
            if let Resolution::SameDirectory(p) = &resolved {
                if let Err(why) = check_same_directory(p, &canon_dir) {
                    prop_assert!(false, "{why} for {:?}", case.spec.raw_display());
                }
                cx.collect("same-directory");
            } else {
                cx.collect(match resolved {
                    Resolution::OutsideDirectory { .. } => "outside",
                    Resolution::NotFound { .. } => "not-found",
                    Resolution::Blocked { .. } => "blocked",
                    Resolution::Sandboxed { .. } | Resolution::SameDirectory(_) => "other",
                });
            }
        }
    }
}

/// Invisible characters hide one name behind another in a confirmation dialog. `parse` must
/// refuse every bidi control, zero-width character and BOM, not only the common ones.
#[derive(Clone, Debug)]
struct InvisibleChar(char);

impl Arbitrary for InvisibleChar {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::constant_from(vec![
            '\u{0000}', '\u{0001}', '\u{001f}', '\u{007f}', '\u{061c}', '\u{180e}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{200e}',
            '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2060}', '\u{2066}', '\u{2067}', '\u{2068}',
            '\u{2069}', '\u{feff}',
        ])
        .map(InvisibleChar)
    }
}

// A name must not hide one character behind another in a confirmation dialog: every bidi
// control, zero-width character and BOM is refused.
#[tear_pbt::test(runs = 200)]
fn gotor_invisible_characters_are_refused(cx: &mut PropCx, c: InvisibleChar) {
    let c = c.0;
    cx.collect(&format!("U+{:04X}", c as u32));
    let name = format!("invoice{c}.pdf");
    if let Ok(path) = gotor::parse(&plain(&name)) {
        prop_assert!(false, "parse accepted U+{:04X} in {:?} as {}", c as u32, name, path.display);
    }
}

// ---------------------------------------------------------------------------------------------
// Optional content: generators
// ---------------------------------------------------------------------------------------------

const OCG_COUNT: usize = 6;

#[derive(Clone, Debug)]
enum Ve {
    Group(usize),
    And(Vec<Ve>),
    Or(Vec<Ve>),
    Not(Box<Ve>),
}

fn ve_gen(depth: usize) -> Gen<Ve> {
    let leaf = pbt_gen::usize_range(0..=OCG_COUNT - 1).map(Ve::Group);
    if depth == 0 {
        return leaf;
    }
    let sub = ve_gen(depth - 1);
    pbt_gen::frequency(vec![
        (6, leaf),
        (2, pbt_gen::vec(sub.clone(), 1..=2).map(Ve::And)),
        (2, pbt_gen::vec(sub.clone(), 1..=2).map(Ve::Or)),
        (1, sub.map(|v| Ve::Not(Box::new(v)))),
    ])
}

fn ve_text(ve: &Ve) -> String {
    match ve {
        Ve::Group(i) => format!("{} 0 R", 10 + i),
        Ve::And(children) => format!("[ /And {} ]", children.iter().map(ve_text).collect::<Vec<_>>().join(" ")),
        Ve::Or(children) => format!("[ /Or {} ]", children.iter().map(ve_text).collect::<Vec<_>>().join(" ")),
        Ve::Not(child) => format!("[ /Not {} ]", ve_text(child)),
    }
}

fn ve_ops(ve: &Ve) -> usize {
    match ve {
        Ve::Group(_) => 0,
        Ve::And(children) | Ve::Or(children) => 1 + children.iter().map(ve_ops).sum::<usize>(),
        Ve::Not(child) => 1 + ve_ops(child),
    }
}

fn ve_depth(ve: &Ve) -> usize {
    match ve {
        Ve::Group(_) => 0,
        Ve::And(children) | Ve::Or(children) => 1 + children.iter().map(ve_depth).max().unwrap_or(0),
        Ve::Not(child) => 1 + ve_depth(child),
    }
}

fn ve_eval(ve: &Ve, active: &[bool]) -> bool {
    match ve {
        Ve::Group(i) => active[*i],
        Ve::And(children) => children.iter().all(|c| ve_eval(c, active)),
        Ve::Or(children) => children.iter().any(|c| ve_eval(c, active)),
        Ve::Not(child) => !ve_eval(child, active),
    }
}

/// A `/VE` value must be an operator array; a bare OCG reference is not an expression.
fn root_ve(tree: Ve) -> Ve {
    match tree {
        Ve::Group(i) => Ve::And(vec![Ve::Group(i)]),
        other => other,
    }
}

#[derive(Clone, Debug)]
struct VeCase {
    tree: Ve,
    active: Vec<bool>,
}

impl Arbitrary for VeCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::usize_range(1..=8).flat_map(|depth| {
            pbt_gen::tuple((ve_gen(depth), pbt_gen::vec(pbt_gen::bool(), OCG_COUNT))).map(|(tree, active)| VeCase { tree: root_ve(tree), active })
        })
    }
}

#[derive(Clone, Debug)]
struct VeOverrideCase {
    tree: Ve,
    active: Vec<bool>,
    policy: &'static str,
}

impl Arbitrary for VeOverrideCase {
    fn arbitrary() -> Gen<Self> {
        let tree = pbt_gen::usize_range(1..=8).flat_map(ve_gen);
        pbt_gen::tuple((tree, pbt_gen::vec(pbt_gen::bool(), OCG_COUNT), pbt_gen::constant_from(vec!["AllOn", "AnyOn", "AnyOff", "AllOff"]))).map(
            |(tree, active, policy)| VeOverrideCase { tree: root_ve(tree), active, policy },
        )
    }
}

#[derive(Clone, Debug)]
enum Ocgs {
    Absent,
    Single(usize),
    Array(Vec<usize>),
}

#[derive(Clone, Debug)]
struct PolicyCase {
    policy: &'static str,
    ocgs: Ocgs,
    active: Vec<bool>,
}

impl Arbitrary for PolicyCase {
    fn arbitrary() -> Gen<Self> {
        let policy = pbt_gen::constant_from(vec!["AllOn", "AnyOn", "AnyOff", "AllOff", "Bogus", ""]);
        let ocgs = pbt_gen::one_of(vec![
            pbt_gen::constant(Ocgs::Absent),
            pbt_gen::usize_range(0..=OCG_COUNT - 1).map(Ocgs::Single),
            pbt_gen::vec(pbt_gen::usize_range(0..=OCG_COUNT - 1), 0..=8).map(Ocgs::Array),
        ]);
        pbt_gen::tuple((policy, ocgs, pbt_gen::vec(pbt_gen::bool(), OCG_COUNT))).map(|(policy, ocgs, active)| PolicyCase { policy, ocgs, active })
    }
}

fn ocg_refs(indices: &[usize]) -> String {
    indices.iter().map(|i| format!("{} 0 R", 10 + i)).collect::<Vec<_>>().join(" ")
}

fn ocmd_pdf(ocmd: &str, extra: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objects = ocg_base_objects(OCG_COUNT, &[]);
    objects.push((16, dict(ocmd)));
    objects.extend_from_slice(extra);
    build_pdf(&objects, 1)
}

fn ocmd_dict(pdf: &Pdf) -> Dict<'_> {
    pdf.xref().get::<Dict<'_>>(ObjectIdentifier::new(16, 0)).expect("the OCMD object is a dictionary")
}

fn visibility(active: &[bool]) -> OcgVisibility {
    OcgVisibility::from_inactive(
        active.iter().enumerate().filter(|(_, on)| !**on).map(|(i, _)| ObjectIdentifier::new(10 + i as u32, 0)),
    )
}

// ---------------------------------------------------------------------------------------------
// Optional content: properties
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test(runs = 400)]
fn ocg_ve_matches_the_boolean_oracle(cx: &mut PropCx, case: VeCase) {
    let ops = ve_ops(&case.tree);
    let depth = ve_depth(&case.tree);
    assume!(ops <= 100);
    cx.collect(&format!("ops:{}", ops.min(40)));
    cx.target(ops as f64, "ve-ops");
    cx.target(depth as f64, "ve-depth");

    let bytes = ocmd_pdf(&format!("<< /Type /OCMD /VE {} >>", ve_text(&case.tree)), &[]);
    let pdf = Pdf::new(bytes).expect("generated OCMD document opens");
    let dict = ocmd_dict(&pdf);
    let vis = visibility(&case.active);
    let got = vis.evaluate_oc_dict(&dict, None);
    let want = ve_eval(&case.tree, &case.active);
    prop_assert_eq!(got, want, "VE {:?} with {:?}", case.tree, case.active);
}

#[tear_pbt::test(runs = 400)]
fn ocg_p_policies_match_the_oracle(cx: &mut PropCx, case: PolicyCase) {
    let ocgs = match &case.ocgs {
        Ocgs::Absent => String::new(),
        Ocgs::Single(i) => format!("/OCGs {} 0 R", 10 + i),
        Ocgs::Array(indices) => format!("/OCGs [{}]", ocg_refs(indices)),
    };
    let policy = if case.policy.is_empty() { String::new() } else { format!("/P /{}", case.policy) };
    let bytes = ocmd_pdf(&format!("<< /Type /OCMD {policy} {ocgs} >>"), &[]);
    let pdf = Pdf::new(bytes).expect("generated OCMD document opens");
    let dict = ocmd_dict(&pdf);
    let vis = visibility(&case.active);
    let got = vis.evaluate_oc_dict(&dict, None);

    let known: Vec<usize> = match &case.ocgs {
        Ocgs::Single(i) => vec![*i],
        Ocgs::Array(indices) => indices.clone(),
        Ocgs::Absent => Vec::new(),
    };
    let active = |i: usize| case.active[i];
    let want = match &case.ocgs {
        Ocgs::Absent => true,
        Ocgs::Single(i) => match case.policy {
            "AllOn" | "AnyOn" => active(*i),
            "AnyOff" | "AllOff" => !active(*i),
            _ => active(*i),
        },
        Ocgs::Array(_) => match case.policy {
            "AllOn" => known.iter().all(|i| active(*i)),
            "AnyOff" => known.iter().any(|i| !active(*i)) || known.is_empty(),
            "AllOff" => known.iter().all(|i| !active(*i)),
            _ => known.iter().any(|i| active(*i)) || known.is_empty(),
        },
    };
    cx.collect(&format!("policy:{}", case.policy));
    prop_assert_eq!(got, want, "policy {:?} /OCGs {:?} with {:?}", case.policy, case.ocgs, case.active);
}

#[tear_pbt::test(runs = 300)]
fn ocg_ve_overrides_ocgs_and_policy(cx: &mut PropCx, case: VeOverrideCase) {
    let ops = ve_ops(&case.tree);
    assume!(ops <= 100);
    cx.target(ops as f64, "ve-ops");
    let all = ocg_refs(&(0..OCG_COUNT).collect::<Vec<_>>());
    let bytes = ocmd_pdf(
        &format!("<< /Type /OCMD /VE {} /OCGs [{all}] /P /{} >>", ve_text(&case.tree), case.policy),
        &[],
    );
    let pdf = Pdf::new(bytes).expect("generated OCMD document opens");
    let dict = ocmd_dict(&pdf);
    let vis = visibility(&case.active);
    let got = vis.evaluate_oc_dict(&dict, None);
    let want = ve_eval(&case.tree, &case.active);
    prop_assert_eq!(got, want, "VE must override /OCGs and /P ({}): {:?} with {:?}", case.policy, case.tree, case.active);
}

#[derive(Clone, Debug)]
struct FixtureName(&'static str);

impl Arbitrary for FixtureName {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::constant_from(vec![
            "chapter.pdf",
            "link.pdf",
            "upper.PDF",
            "escape.pdf",
            "dir.pdf",
            "missing.pdf",
            "../chapter.pdf",
            "sub/../chapter.pdf",
            "/etc/chapter.pdf",
            "con",
        ])
        .map(FixtureName)
    }
}

#[tear_pbt::test(runs = 100)]
fn gotor_resolve_classifies_known_paths(cx: &mut PropCx, name: FixtureName) {
    let dir = fixture_dir();
    let canon_dir = std::fs::canonicalize(dir).expect("canonical fixture directory");
    let spec = plain(name.0);
    let resolved = gotor::resolve(&spec, Some(dir));
    cx.collect(name.0);
    match name.0 {
        "chapter.pdf" | "link.pdf" | "upper.PDF" | "sub/../chapter.pdf" => {
            let Resolution::SameDirectory(path) = &resolved else {
                prop_assert!(false, "{:?} resolved as {resolved:?}", name.0);
                return;
            };
            if let Err(why) = check_same_directory(path, &canon_dir) {
                prop_assert!(false, "{why} for {:?}", name.0);
            }
        }
        "escape.pdf" => {
            #[cfg(unix)]
            prop_assert!(matches!(resolved, Resolution::OutsideDirectory { reason: reader_core::gotor::Outside::Symlink, .. }), "{resolved:?}");
            #[cfg(not(unix))]
            prop_assert!(matches!(resolved, Resolution::NotFound { .. }), "{resolved:?}");
        }
        "dir.pdf" => prop_assert!(matches!(resolved, Resolution::Blocked { reason: Refusal::Folder }), "{resolved:?}"),
        "missing.pdf" => prop_assert!(matches!(resolved, Resolution::NotFound { .. }), "{resolved:?}"),
        "../chapter.pdf" => prop_assert!(
            matches!(resolved, Resolution::OutsideDirectory { reason: reader_core::gotor::Outside::ParentEscape, .. }),
            "{resolved:?}"
        ),
        "/etc/chapter.pdf" => prop_assert!(
            matches!(resolved, Resolution::OutsideDirectory { reason: reader_core::gotor::Outside::Absolute, .. }),
            "{resolved:?}"
        ),
        "con" => prop_assert!(matches!(resolved, Resolution::Blocked { reason: Refusal::ReservedName }), "{resolved:?}"),
        _ => {}
    }
}

#[derive(Clone, Debug)]
struct WideVeCase {
    conjunction: bool,
    operands: Vec<usize>,
    active: Vec<bool>,
}

impl Arbitrary for WideVeCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((
            pbt_gen::bool(),
            pbt_gen::vec(pbt_gen::usize_range(0..=OCG_COUNT - 1), 1..=64),
            pbt_gen::vec(pbt_gen::bool(), OCG_COUNT),
        ))
        .map(|(conjunction, operands, active)| WideVeCase { conjunction, operands, active })
    }
}

/// A single `/VE` level with up to 64 operands: the cap the standard allows before nesting.
#[tear_pbt::test(runs = 300)]
fn ocg_wide_ve_matches_the_boolean_oracle(cx: &mut PropCx, case: WideVeCase) {
    let operator = if case.conjunction { "And" } else { "Or" };
    cx.target(case.operands.len() as f64, "operands");
    let bytes = ocmd_pdf(&format!("<< /Type /OCMD /VE [ /{operator} {} ] >>", ocg_refs(&case.operands)), &[]);
    let pdf = Pdf::new(bytes).expect("generated OCMD document opens");
    let dict = ocmd_dict(&pdf);
    let vis = visibility(&case.active);
    let got = vis.evaluate_oc_dict(&dict, None);
    let want = if case.conjunction {
        case.operands.iter().all(|i| case.active[*i])
    } else {
        case.operands.iter().any(|i| case.active[*i])
    };
    prop_assert_eq!(got, want, "wide /{operator} {:?} with {:?}", case.operands, case.active);
}

#[derive(Clone, Copy, Debug)]
enum HostileVe {
    Deep(usize),
    Cycle,
    Fanout(usize),
    Malformed(usize),
}

const MALFORMED_VE: [&str; 8] = [
    "[]",
    "[ /And ]",
    "[ /Or ]",
    "[ /Not ]",
    "[ /Xor 10 0 R ]",
    "[ 10 0 R ]",
    "[ /And 42 true null ]",
    "[ /Not 42 10 0 R ]",
];

#[derive(Clone, Debug)]
struct HostileCase {
    kind: HostileVe,
    active: Vec<bool>,
}

impl Arbitrary for HostileCase {
    fn arbitrary() -> Gen<Self> {
        let kind = pbt_gen::one_of(vec![
            pbt_gen::usize_range(40..=70).map(HostileVe::Deep),
            pbt_gen::constant(HostileVe::Cycle),
            pbt_gen::usize_range(300..=450).map(HostileVe::Fanout),
            pbt_gen::usize_range(0..=MALFORMED_VE.len() - 1).map(HostileVe::Malformed),
        ]);
        pbt_gen::tuple((kind, pbt_gen::vec(pbt_gen::bool(), OCG_COUNT))).map(|(kind, active)| HostileCase { kind, active })
    }
}

fn hostile_pdf(kind: HostileVe) -> Vec<u8> {
    match kind {
        HostileVe::Deep(depth) => {
            let mut tree = "10 0 R".to_string();
            for _ in 0..depth {
                tree = format!("/And [ {tree} ]");
            }
            ocmd_pdf(&format!("<< /Type /OCMD /VE [ {tree} ] >>"), &[])
        }
        HostileVe::Cycle => {
            let extra = vec![(17, dict("[ /And 18 0 R ]")), (18, dict("[ /Or 17 0 R ]"))];
            ocmd_pdf("<< /Type /OCMD /VE 17 0 R >>", &extra)
        }
        HostileVe::Fanout(count) => {
            let refs = (0..count).map(|i| format!("{} 0 R", 10 + i % OCG_COUNT)).collect::<Vec<_>>().join(" ");
            ocmd_pdf(&format!("<< /Type /OCMD /VE [ /Or {refs} ] >>"), &[])
        }
        HostileVe::Malformed(index) => ocmd_pdf(&format!("<< /Type /OCMD /VE {} >>", MALFORMED_VE[index]), &[]),
    }
}

#[tear_pbt::test(runs = 300)]
fn ocg_hostile_ve_terminates_without_panic(cx: &mut PropCx, case: HostileCase) {
    let bytes = hostile_pdf(case.kind);
    let pdf = Pdf::new(bytes).expect("hostile VE document opens");
    let dict = ocmd_dict(&pdf);
    let vis = visibility(&case.active);
    let got = vis.evaluate_oc_dict(&dict, None);
    match case.kind {
        HostileVe::Deep(depth) => {
            cx.target(depth as f64, "ve-depth");
            // Nesting past the cap fails open: the chain of Ands sees True.
            prop_assert!(got, "deep VE must fail open");
        }
        HostileVe::Cycle => prop_assert!(got, "cyclic VE must fail open"),
        HostileVe::Fanout(count) => {
            cx.target(count as f64, "ve-fanout");
            prop_assert_eq!(got, case.active.iter().any(|on| *on));
        }
        HostileVe::Malformed(index) => {
            cx.collect("malformed");
            cx.target(index as f64, "malformed-index");
        }
    }
}

#[derive(Clone, Debug)]
struct LayerCase {
    base: &'static str,
    on: Vec<usize>,
    off: Vec<usize>,
    usage: Vec<(usize, bool)>,
    locked: Vec<usize>,
    rbgroups: Vec<Vec<usize>>,
    order: bool,
}

impl Arbitrary for LayerCase {
    fn arbitrary() -> Gen<Self> {
        let index = pbt_gen::usize_range(0..=OCG_COUNT - 1);
        pbt_gen::tuple((
            pbt_gen::constant_from(vec!["ON", "OFF", "Unchanged", "Bogus"]),
            pbt_gen::vec(index.clone(), 0..=6),
            pbt_gen::vec(index.clone(), 0..=6),
            pbt_gen::vec(pbt_gen::tuple((index.clone(), pbt_gen::bool())), 0..=4),
            pbt_gen::vec(index.clone(), 0..=3),
            pbt_gen::vec(pbt_gen::vec(index, 0..=3), 0..=3),
            pbt_gen::bool(),
        ))
        .map(|(base, on, off, usage, locked, rbgroups, order)| LayerCase { base, on, off, usage, locked, rbgroups, order })
    }
}

fn layer_pdf(case: &LayerCase) -> Vec<u8> {
    let refs = ocg_refs(&(0..OCG_COUNT).collect::<Vec<_>>());
    let on = ocg_refs(&case.on);
    let off = ocg_refs(&case.off);
    let locked = ocg_refs(&case.locked);
    let rbgroups = case.rbgroups.iter().map(|g| format!("[{}]", ocg_refs(g))).collect::<Vec<_>>().join(" ");
    let order = if case.order { format!(" /Order [{refs}]") } else { String::new() };
    let applications = if case.usage.is_empty() {
        String::new()
    } else {
        let mut seen = HashSet::new();
        let usage_indices: Vec<usize> = case.usage.iter().map(|(i, _)| *i).filter(|i| seen.insert(*i)).collect();
        let usage_refs = ocg_refs(&usage_indices);
        format!(" /AS [<< /Event /View /Category [/View] /OCGs [{usage_refs}] >>]")
    };
    let config = format!(
        "<< /BaseState /{} /ON [{on}] /OFF [{off}] /Locked [{locked}] /RBGroups [{rbgroups}]{order}{applications} >>",
        case.base
    );
    let mut objects = ocg_base_objects(OCG_COUNT, &case.usage);
    objects[0] = (
        1,
        dict(format!(
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [{refs}] /D {config} >> >>"
        )),
    );
    build_pdf(&objects, 1)
}

fn expected_inactive(case: &LayerCase) -> HashSet<usize> {
    let mut inactive = HashSet::new();
    if case.base == "OFF" {
        inactive.extend(0..OCG_COUNT);
    }
    for index in &case.on {
        inactive.remove(index);
    }
    for index in &case.off {
        inactive.insert(*index);
    }
    let mut applied: HashSet<usize> = HashSet::new();
    for (index, on) in &case.usage {
        if !applied.insert(*index) {
            continue;
        }
        if *on {
            inactive.remove(index);
        } else {
            inactive.insert(*index);
        }
    }
    inactive.retain(|index| *index < OCG_COUNT);
    inactive
}

#[tear_pbt::test(runs = 300)]
fn ocg_catalog_default_state_matches_the_dictionary(cx: &mut PropCx, case: LayerCase) {
    let bytes = layer_pdf(&case);
    let doc = Document::from_bytes(bytes, None).expect("generated layer document opens");
    prop_assert!(doc.has_ocgs());
    prop_assert!(doc.has_layers());
    let catalog = doc.layers().expect("the document has layers");
    prop_assert_eq!(catalog.groups.len(), OCG_COUNT);

    let expected = expected_inactive(&case);
    for i in 0..OCG_COUNT {
        let id = LayerId::new(10 + i as u32, 0);
        let group = catalog.group(id).unwrap_or_else(|| panic!("group {i} missing"));
        prop_assert_eq!(group.default_visible, !expected.contains(&i), "group {i} default");
        prop_assert_eq!(group.locked, case.locked.contains(&i), "group {i} locked");
        prop_assert_eq!(group.name.as_str(), format!("Layer {i}"));
    }
    let expected_ids: HashSet<LayerId> = expected.iter().map(|i| LayerId::new(10 + *i as u32, 0)).collect();
    let snapshot = doc.layer_snapshot().expect("a snapshot");
    prop_assert_eq!(&snapshot.inactive, &expected_ids);
    prop_assert!(snapshot.is_default);
    prop_assert_eq!(doc.reset_layers(), false, "reset from the default state changes nothing");

    // A radio-button group is at most one on: turning the first member on turns its siblings off.
    let pivot = LayerId::new(10, 0);
    if !case.locked.contains(&0) {
        let before = doc.layer_generation();
        let result = doc.set_layer_visible(pivot, true);
        prop_assert!(result != LayerToggleResult::Locked);
        let after = doc.layer_generation();
        match result {
            LayerToggleResult::Changed { generation } => {
                prop_assert_eq!(after, before + 1);
                prop_assert_eq!(generation, after);
            }
            _ => prop_assert_eq!(after, before),
        }
        let snapshot = doc.layer_snapshot().expect("a snapshot after a toggle");
        prop_assert!(!snapshot.inactive.contains(&pivot));
        for group in &catalog.rb_groups {
            if group.contains(&pivot) {
                for sibling in group {
                    prop_assert!(sibling == &pivot || snapshot.inactive.contains(sibling), "radio siblings stay off");
                }
            }
        }
        cx.collect(if doc.reset_layers() { "reset-changed" } else { "reset-unchanged" });
        prop_assert!(doc.layer_snapshot().expect("snapshot after reset").is_default);
    }
}

// ---------------------------------------------------------------------------------------------
// Transitions: generators
// ---------------------------------------------------------------------------------------------

fn special_f32() -> Gen<f32> {
    pbt_gen::one_of(vec![
        pbt_gen::f32(),
        pbt_gen::constant(f32::NAN),
        pbt_gen::constant(f32::INFINITY),
        pbt_gen::constant(f32::NEG_INFINITY),
        pbt_gen::constant(-0.0),
        pbt_gen::constant(f32::MAX),
        pbt_gen::constant(f32::MIN),
        pbt_gen::constant(f32::MIN_POSITIVE),
    ])
}

fn style_gen() -> Gen<TransitionStyle> {
    pbt_gen::constant_from(vec![
        TransitionStyle::Split,
        TransitionStyle::Blinds,
        TransitionStyle::Box,
        TransitionStyle::Wipe,
        TransitionStyle::Dissolve,
        TransitionStyle::Glitter,
        TransitionStyle::Replace,
        TransitionStyle::Fly,
        TransitionStyle::Push,
        TransitionStyle::Cover,
        TransitionStyle::Uncover,
        TransitionStyle::Fade,
    ])
}

fn direction_gen() -> Gen<TransitionDirection> {
    pbt_gen::one_of(vec![pbt_gen::u16_range(0..=u16::MAX).map(TransitionDirection::Degrees), pbt_gen::constant(TransitionDirection::None)])
}

fn page_transition_gen() -> Gen<PageTransition> {
    pbt_gen::tuple((
        style_gen(),
        special_f32(),
        pbt_gen::constant_from(vec![TransitionDimension::Horizontal, TransitionDimension::Vertical]),
        pbt_gen::constant_from(vec![TransitionMotion::Inward, TransitionMotion::Outward]),
        direction_gen(),
        special_f32(),
        pbt_gen::bool(),
    ))
    .map(|(style, duration, dimension, motion, direction, scale, opaque)| PageTransition {
        style,
        duration,
        dimension,
        motion,
        direction,
        scale,
        opaque,
    })
}

#[derive(Clone, Debug)]
struct TransSpec(PageTransition);

impl Arbitrary for TransSpec {
    fn arbitrary() -> Gen<Self> {
        page_transition_gen().map(TransSpec)
    }
}

#[derive(Clone, Debug)]
struct SampleCase {
    spec: PageTransition,
    t: f32,
    old: RectF,
    new: RectF,
    stage: [f32; 2],
}

impl Arbitrary for SampleCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((
            page_transition_gen(),
            special_f32(),
            pbt_gen::tuple((pbt_gen::usize_range(0..=1200), pbt_gen::usize_range(0..=900))),
            pbt_gen::tuple((pbt_gen::usize_range(0..=1200), pbt_gen::usize_range(0..=900))),
            pbt_gen::tuple((pbt_gen::usize_range(1..=2400), pbt_gen::usize_range(1..=1800))),
        ))
        .map(|(spec, t, (w0, h0), (w1, h1), (sw, sh))| SampleCase {
            spec,
            t,
            old: RectF::new(0.0, 0.0, w0 as f32, h0 as f32),
            new: RectF::new(40.0, 30.0, w1 as f32, h1 as f32),
            stage: [sw as f32, sh as f32],
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Transitions: properties
// ---------------------------------------------------------------------------------------------

// A Fly with `/Di /None` (or 315) and `/SS 1` normalises to a Replace cut that keeps its
// fixed point, so normalising a second time is a no-op.
#[tear_pbt::test(runs = 500)]
fn transition_normalization_is_idempotent(cx: &mut PropCx, spec: TransSpec) {
    cx.target(spec.0.duration.abs().min(1e6) as f64, "duration");
    let once = spec.0.normalized();
    let twice = once.normalized();
    prop_assert_eq!(twice, once, "normalized() must be idempotent for {:?}", spec.0);
}

#[tear_pbt::test(runs = 500)]
fn transition_effective_durations_are_bounded(cx: &mut PropCx, spec: TransSpec) {
    let duration = spec.0.effective_duration();
    prop_assert!(duration.is_finite(), "effective_duration() is not finite: {duration}");
    prop_assert!((0.0..=TRANSITION_MAX_SECS).contains(&duration), "effective_duration() out of range: {duration}");
    if spec.0.style == TransitionStyle::Replace {
        prop_assert_eq!(duration, 0.0);
    } else {
        prop_assert!(duration >= 0.01);
    }

    let reduced = spec.0.effective(true);
    if reduced.style != TransitionStyle::Replace {
        prop_assert_eq!(reduced.style, TransitionStyle::Fade, "Reduce Motion plays a fade");
        prop_assert!(reduced.duration.is_finite());
        prop_assert!(reduced.duration <= REDUCED_FADE_MAX, "reduced fade {} exceeds {}", reduced.duration, REDUCED_FADE_MAX);
    }
    cx.collect(&format!("style:{:?}", spec.0.style));
}

fn assert_finite_rect(rect: RectF, what: &str) {
    prop_assert!(rect.x.is_finite() && rect.y.is_finite() && rect.w.is_finite() && rect.h.is_finite(), "{what} is not finite: {rect:?}");
    prop_assert!(rect.w >= 0.0 && rect.h >= 0.0, "{what} has a negative extent: {rect:?}");
}

#[tear_pbt::test(runs = 500)]
fn transition_sample_never_panics_and_stays_finite(cx: &mut PropCx, case: SampleCase) {
    cx.collect(&format!("style:{:?}", case.spec.style));
    let plan = TransitionPlan::new(case.spec, false, 0, 1, case.stage, case.old, case.new);
    let frame = plan.sample(case.t);
    prop_assert!(frame.progress.is_finite());
    prop_assert!((0.0..=1.0).contains(&frame.progress));
    for layer in frame.layers.iter().flatten() {
        prop_assert!(layer.opacity.is_finite() && (0.0..=1.0).contains(&layer.opacity), "opacity {}", layer.opacity);
        prop_assert!(layer.scale.is_finite() && layer.scale > 0.0, "scale {}", layer.scale);
        prop_assert!(layer.offset[0].is_finite() && layer.offset[1].is_finite(), "offset {:?}", layer.offset);
        assert_finite_rect(layer.rect, "layer rect");
        prop_assert!(usize::from(layer.clip_count) <= MAX_CLIPS);
        for clip in layer.clips.iter().take(usize::from(layer.clip_count)) {
            assert_finite_rect(*clip, "clip");
        }
    }
    let end = plan.sample(1.0);
    prop_assert!(end.done, "sample(1.0) must be done");
    prop_assert!(plan.sample(f32::INFINITY).done);
    prop_assert!(!plan.sample(f32::NAN).done || plan.duration_ms() == 0 || plan.style() == TransitionStyle::Replace);
}

#[derive(Clone, Debug)]
struct MaskCase {
    style: TransitionStyle,
    direction: TransitionDirection,
    width: u32,
    height: u32,
    steps: Vec<f32>,
}

impl Arbitrary for MaskCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((
            pbt_gen::constant_from(vec![TransitionStyle::Dissolve, TransitionStyle::Glitter, TransitionStyle::Wipe]),
            pbt_gen::one_of(vec![pbt_gen::constant(TransitionDirection::Degrees(315)), direction_gen()]),
            pbt_gen::u32_range(24..=96),
            pbt_gen::u32_range(16..=64),
            pbt_gen::vec(pbt_gen::f32_range(0.0..=1.0), 0..=6),
        ))
        .map(|(style, direction, width, height, mut steps)| {
            steps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            MaskCase { style, direction, width, height, steps }
        })
    }
}

#[tear_pbt::test(runs = 300)]
fn transition_mask_reveals_monotonically_and_fully(cx: &mut PropCx, case: MaskCase) {
    use reader_core::transition::{MaskMode, TransitionStyle as Style};

    // The diagonal Wipe needs its 315 direction to build a mask; Glitter and Dissolve ignore it.
    let direction = if case.style == Style::Wipe { TransitionDirection::Degrees(315) } else { case.direction };
    let spec = PageTransition { style: case.style, duration: 1.0, direction, ..PageTransition::default() };
    let rect = RectF::new(0.0, 0.0, case.width as f32, case.height as f32);
    let plan = TransitionPlan::new(spec, false, 0, 1, [case.width as f32, case.height as f32], rect, rect);
    let mask = plan.mask().expect("Dissolve, Glitter and the diagonal Wipe have a mask");
    let (w, h) = (case.width as usize, case.height as usize);
    let pixels = w * h;

    let mut old = vec![0u8; pixels * 4];
    let mut new = vec![0u8; pixels * 4];
    for i in 0..pixels {
        old[i * 4] = (i * 13 + 5) as u8;
        old[i * 4 + 1] = 7;
        old[i * 4 + 2] = 11;
        old[i * 4 + 3] = 255;
        new[i * 4] = (i * 37 + 19) as u8;
        new[i * 4 + 1] = 211;
        new[i * 4 + 2] = 173;
        new[i * 4 + 3] = 255;
    }
    let mut dst = old.clone();
    let mut revealed = vec![false; pixels];
    let mut bounds = Vec::with_capacity(case.steps.len() + 2);
    bounds.push(0.0_f32);
    bounds.extend(case.steps.iter().copied());
    bounds.push(1.0);
    for pair in bounds.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        prop_assert!(prev <= next);
        mask.apply_delta_rgba(&mut dst, &new, case.width, case.height, prev, next);
        for (i, shown) in revealed.iter_mut().enumerate() {
            let range = i * 4..i * 4 + 4;
            let is_old = dst[range.clone()] == old[range.clone()];
            let is_new = dst[range.clone()] == new[range.clone()];
            prop_assert!(is_old || is_new, "pixel {i} is neither old nor new at t={next}");
            if *shown {
                prop_assert!(is_new, "pixel {i} reverted to old at t={next}");
            }
            *shown |= is_new;
        }
    }
    prop_assert_eq!(dst, new, "t = 1.0 must show the new page everywhere");
    prop_assert_eq!(mask.rg8_bytes().len(), mask.cols as usize * mask.rows as usize * 2);
    prop_assert!(matches!(mask.mode, MaskMode::Dissolve | MaskMode::Glitter | MaskMode::DiagonalWipe));
    cx.collect(&format!("mode:{:?}", mask.mode));
}

// ---------------------------------------------------------------------------------------------
// /Trans and /Dur dictionaries read from crafted PDFs
// ---------------------------------------------------------------------------------------------

const STYLE_NAMES: [&str; 14] = ["Split", "Blinds", "Box", "Wipe", "Dissolve", "Glitter", "R", "Fly", "Push", "Cover", "Uncover", "Fade", "Replace", "split"];
const DIM_NAMES: [&str; 3] = ["H", "V", "X"];
const MOTION_NAMES: [&str; 3] = ["I", "O", "X"];

#[derive(Clone, Debug)]
enum DiBuild {
    Absent,
    Number(f32),
    NoneName,
    OtherName,
}

#[derive(Clone, Debug)]
struct TransBuild {
    style: Option<&'static str>,
    duration: Option<f32>,
    dimension: Option<&'static str>,
    motion: Option<&'static str>,
    direction: DiBuild,
    scale: Option<f32>,
    opaque: Option<bool>,
    dur: Option<f32>,
}

fn pdf_number(x: f32) -> String {
    format!("{x}")
}

fn number_gen() -> Gen<f32> {
    pbt_gen::one_of(vec![
        pbt_gen::f32_range(-10000.0..=10000.0),
        pbt_gen::constant_from(vec![0.0, 0.001, 0.01, 0.5, 1.0, 1.5, 60.0, 61.0, 315.0, 360.0, 1000.0]),
    ])
}

impl Arbitrary for TransBuild {
    fn arbitrary() -> Gen<Self> {
        let di = pbt_gen::one_of(vec![
            pbt_gen::constant(DiBuild::Absent),
            number_gen().map(DiBuild::Number),
            pbt_gen::constant(DiBuild::NoneName),
            pbt_gen::constant(DiBuild::OtherName),
        ]);
        pbt_gen::tuple((
            pbt_gen::option(pbt_gen::constant_from(STYLE_NAMES.to_vec())),
            pbt_gen::option(number_gen()),
            pbt_gen::option(pbt_gen::constant_from(DIM_NAMES.to_vec())),
            pbt_gen::option(pbt_gen::constant_from(MOTION_NAMES.to_vec())),
            di,
            pbt_gen::option(number_gen()),
            pbt_gen::option(pbt_gen::bool()),
            pbt_gen::option(number_gen()),
        ))
        .map(|(style, duration, dimension, motion, direction, scale, opaque, dur)| TransBuild {
            style,
            duration,
            dimension,
            motion,
            direction,
            scale,
            opaque,
            dur,
        })
    }
}

#[derive(Clone, Debug)]
struct PresentationCase {
    first: TransBuild,
    second: TransBuild,
}

impl Arbitrary for PresentationCase {
    fn arbitrary() -> Gen<Self> {
        pbt_gen::tuple((TransBuild::arbitrary(), TransBuild::arbitrary())).map(|(first, second)| PresentationCase { first, second })
    }
}

fn trans_dict(build: &TransBuild) -> String {
    let mut out = String::from("<<");
    if let Some(style) = build.style {
        out.push_str(&format!(" /S /{style}"));
    }
    if let Some(duration) = build.duration {
        out.push_str(&format!(" /D {}", pdf_number(duration)));
    }
    if let Some(dimension) = build.dimension {
        out.push_str(&format!(" /Dm /{dimension}"));
    }
    if let Some(motion) = build.motion {
        out.push_str(&format!(" /M /{motion}"));
    }
    match build.direction {
        DiBuild::Absent => {}
        DiBuild::Number(value) => out.push_str(&format!(" /Di {}", pdf_number(value))),
        DiBuild::NoneName => out.push_str(" /Di /None"),
        DiBuild::OtherName => out.push_str(" /Di /Sideways"),
    }
    if let Some(scale) = build.scale {
        out.push_str(&format!(" /SS {}", pdf_number(scale)));
    }
    if let Some(opaque) = build.opaque {
        out.push_str(if opaque { " /B true" } else { " /B false" });
    }
    out.push_str(" >>");
    out
}

fn snap_direction(value: f32) -> TransitionDirection {
    if !value.is_finite() {
        return TransitionDirection::Degrees(0);
    }
    let d = value.rem_euclid(360.0);
    for candidate in [0.0_f32, 90.0, 180.0, 270.0, 315.0] {
        let raw = (d - candidate).abs();
        if raw.min(360.0 - raw) <= 0.5 {
            return TransitionDirection::Degrees(candidate as u16);
        }
    }
    TransitionDirection::Degrees(0)
}

fn expected_transition(build: &TransBuild) -> PageTransition {
    let style = build.style.map(TransitionStyle::from_pdf_name).unwrap_or_default();
    let dimension = build.dimension.map(TransitionDimension::from_pdf_name).unwrap_or_default();
    let motion = build.motion.map(TransitionMotion::from_pdf_name).unwrap_or_default();
    let direction = match build.direction {
        DiBuild::Absent => TransitionDirection::Degrees(0),
        DiBuild::Number(value) => snap_direction(value),
        DiBuild::NoneName => TransitionDirection::None,
        DiBuild::OtherName => TransitionDirection::Degrees(0),
    };
    let scale = build.scale.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0);
    PageTransition {
        style,
        duration: build.duration.unwrap_or(1.0),
        dimension,
        motion,
        direction,
        scale,
        opaque: build.opaque.unwrap_or(false),
    }
    .normalized()
}

fn presentation_pdf(case: &PresentationCase) -> Vec<u8> {
    let page = |trans: &str, dur: &str| {
        dict(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >>{trans}{dur} >>"
        ))
    };
    let dur = |build: &TransBuild| match build.dur {
        Some(value) => format!(" /Dur {}", pdf_number(value)),
        None => String::new(),
    };
    let parent_trans = " /Trans << /S /Split /D 5 >> /Dur 9";
    let first_trans = format!(" /Trans {}", trans_dict(&case.first));
    let second_trans = format!(" /Trans {}", trans_dict(&case.second));
    let objects = vec![
        (1, dict("<< /Type /Catalog /Pages 2 0 R >>")),
        (2, dict(format!("<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3{parent_trans} >>"))),
        (3, page("", "")),
        (4, page(&first_trans, &dur(&case.first))),
        (5, page(&second_trans, &dur(&case.second))),
    ];
    build_pdf(&objects, 1)
}

#[tear_pbt::test(runs = 300)]
fn transition_presentation_parses_trans_and_dur_without_inheritance(cx: &mut PropCx, case: PresentationCase) {
    let bytes = presentation_pdf(&case);
    let doc = Document::from_bytes(bytes, None).expect("crafted presentation document opens");
    prop_assert_eq!(doc.page_count(), 3);

    // The parent /Pages carries /Trans and /Dur; they belong to no page, so page 0 is empty.
    let parent_page = doc.page_presentation(0);
    prop_assert!(parent_page.is_empty(), "a parent's /Trans or /Dur was inherited: {parent_page:?}");
    prop_assert_eq!(doc.page_presentation(3), reader_core::transition::PagePresentation::default());

    for (page, build) in [(1usize, &case.first), (2usize, &case.second)] {
        let presentation = doc.page_presentation(page);
        prop_assert_eq!(presentation.transition, Some(expected_transition(build)), "page {page} transition");
        let want_duration = build.dur.filter(|d| d.is_finite() && *d >= 0.0);
        prop_assert_eq!(presentation.duration, want_duration, "page {page} /Dur");
        let want_secs = want_duration.map(|d| d.min(86_400.0));
        prop_assert_eq!(presentation.duration_secs(), want_secs, "page {page} duration_secs");
        cx.collect(&format!("style:{:?}", expected_transition(build).style));
    }
}
