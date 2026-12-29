//! The mobile apps' words from the Fluent files: en.ftl's `mobile-*` messages and those every
//! app shares (their comment starts "All apps", or "Both apps" for one the desktop doesn't show
//! yet), and their translations, as Android string resources (`values-<lang>/strings.xml` with `<plurals>`, and
//! `locales_config.xml` for the per-app language) and an iOS string catalog
//! (`Localizable.xcstrings`, plurals as substitutions) with typed accessors (`Strings.swift`, as
//! the desktop's `t::`). A message a translation lacks, or whose variables don't match the English,
//! is English there, with a warning.
//!
//! `scripts/mobile-strings.sh` runs this and stamps the result; `scripts/guardrails.sh` checks the
//! stamp. Android's resource names are the ids without `mobile-` (`open_file`); Swift's, camel
//! case (`Strings.openFile`, `Strings.pageOf(page, count)`). A shared message keeps them: `save-copy`
//! is `save_copy` and `Strings.saveCopy`, as `mobile-save-copy` would be.

use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement, VariantKey};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// The languages besides English: their tag, Android's resource qualifier, whether they read
/// right to left, and their CLDR plural categories (as build.rs's `KNOWN`).
const LANGS: &[(&str, &str, bool, &[&str])] = &[
    ("ar", "ar", true, &["zero", "one", "two", "few", "many", "other"]),
    ("de", "de", false, &["one", "other"]),
    ("es", "es", false, &["one", "many", "other"]),
    ("fr", "fr", false, &["one", "many", "other"]),
    ("hi", "hi", false, &["one", "other"]),
    ("id", "in", false, &["other"]),
    ("it", "it", false, &["one", "many", "other"]),
    ("ja", "ja", false, &["other"]),
    ("ko", "ko", false, &["other"]),
    ("pt-BR", "pt-rBR", false, &["one", "many", "other"]),
    ("ru", "ru", false, &["one", "few", "many", "other"]),
    ("tr", "tr", false, &["one", "other"]),
    ("zh-Hans", "b+zh+Hans", false, &["other"]),
    ("zh-Hant", "b+zh+Hant", false, &["other"]),
];
const ENGLISH: &[&str] = &["one", "other"];

/// Variables that are numbers (`%d`, `%lld`); the rest are strings.
const NUMBERS: &[&str] = &["count", "page", "current", "from", "to", "status", "angle"];

/// A message's text: pieces, or per plural category pieces (the selector a variable).
enum Text {
    Single(Vec<Piece>),
    Plural(BTreeMap<String, Vec<Piece>>),
}

enum Piece {
    Lit(String),
    Var(String),
}

/// A language's tag, Android qualifier, right-to-left, plural categories and texts.
type Lang = (&'static str, &'static str, bool, &'static [&'static str], BTreeMap<String, Text>);

/// Which app shows a message: its comment says (`Android, …`, `iOS, …`, `Both apps, …`, or `All apps, …`
/// for one the desktop shows too).
#[derive(Clone, Copy, PartialEq)]
enum Platform {
    Android,
    Ios,
    Both,
}

struct Message {
    platform: Platform,
    id: String,
    comment: String,
    vars: Vec<String>,
    selector: Option<String>,
}

/// Messages that are Info.plist values on iOS: (message id, Info.plist key).
const PLIST: [(&str, &str); 1] = [("mobile-camera-usage", "NSCameraUsageDescription")];

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let locales = root.join("crates/i18n/locales");
    let read = |tag: &str| std::fs::read_to_string(locales.join(format!("{tag}.ftl"))).unwrap_or_else(|e| panic!("locales/{tag}.ftl: {e}"));
    let en_src = read("en");
    let en = fluent_syntax::parser::parse(en_src.as_str()).unwrap_or_else(|_| panic!("en.ftl doesn't parse"));
    let mut messages = Vec::new();
    let mut english = BTreeMap::new();
    for e in &en.body {
        if let Entry::Message(m) = e {
            let comment = m.comment.as_ref().map(|c| c.content.join(" ")).unwrap_or_default();
            let platform = if comment.starts_with("Both apps") || comment.starts_with("All apps") {
                Platform::Both
            } else if comment.starts_with("Android") {
                Platform::Android
            } else if comment.starts_with("iOS") {
                Platform::Ios
            } else if m.id.name.starts_with("mobile-") {
                panic!("en.ftl: {}: its comment must start with the app that shows it (Android, iOS or Both apps)", m.id.name)
            } else {
                continue;
            };
            let p = m.value.as_ref().expect("a value");
            let (mut vars, mut selector) = (Vec::new(), None);
            walk(p, &mut vars, &mut selector);
            english.insert(m.id.name.to_string(), text(p, &selector));
            messages.push(Message { platform, id: m.id.name.to_string(), comment, vars, selector });
        }
    }
    for f in std::fs::read_dir(&locales).unwrap().flatten() {
        let tag = f.file_name().to_string_lossy().trim_end_matches(".ftl").to_string();
        assert!(tag == "en" || LANGS.iter().any(|l| l.0 == tag), "locales/{tag}.ftl: a language the mobile apps don't list (LANGS)");
    }
    // The app's languages, where each platform lists them: iOS's Info.plist (Settings offers them
    // as the app's own language) and the manifest's locale config (Android 13's).
    let plist = std::fs::read_to_string(root.join("apps/ios/Sources/Info.plist")).expect("Info.plist");
    for tag in std::iter::once("en").chain(LANGS.iter().map(|l| l.0)) {
        assert!(plist.contains(&format!("<string>{tag}</string>")), "apps/ios/Sources/Info.plist: CFBundleLocalizations lacks {tag}");
    }
    let manifest = std::fs::read_to_string(root.join("apps/android/app/src/main/AndroidManifest.xml")).expect("the manifest");
    assert!(manifest.contains("android:localeConfig=\"@xml/locales_config\""), "the Android manifest doesn't name xml/locales_config");
    // Every language's texts, English where a translation lacks one or doesn't fit.
    let mut all: Vec<Lang> = vec![("en", "", false, ENGLISH, english)];
    for &(tag, qualifier, rtl, cats) in LANGS {
        let src = read(tag);
        let res = match fluent_syntax::parser::parse(src.as_str()) {
            Ok(r) => r,
            Err((r, _)) => r,
        };
        let mut texts = BTreeMap::new();
        for m in &messages {
            let found = res.body.iter().find_map(|e| match e {
                Entry::Message(t) if t.id.name == m.id => t.value.as_ref(),
                _ => None,
            });
            let t = found.and_then(|p| {
                let (mut vars, mut selector) = (Vec::new(), None);
                walk(p, &mut vars, &mut selector);
                let fits = vars.iter().all(|v| m.vars.contains(v)) && selector == m.selector;
                if !fits {
                    eprintln!("warning: locales/{tag}.ftl: {}: its variables or plural don't match the English (shown in English)", m.id);
                }
                fits.then(|| text(p, &selector))
            });
            if found.is_none() {
                eprintln!("warning: locales/{tag}.ftl: {} missing (shown in English)", m.id);
            }
            if let Some(t) = t {
                texts.insert(m.id.clone(), t);
            }
        }
        all.push((tag, qualifier, rtl, cats, texts));
    }
    let english = &all[0].4;

    // Android.
    let res = root.join("apps/android/app/src/main/res");
    for (tag, qualifier, rtl, cats, texts) in &all {
        let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Made by scripts/mobile-strings.sh from crates/i18n/locales (en.ftl's mobile-* and shared messages); don't edit. -->\n<resources>\n");
        // Android's own and both apps' (iOS's would be unused resources).
        for m in messages.iter().filter(|m| m.platform != Platform::Ios) {
            let name = m.id.trim_start_matches("mobile-").replace('-', "_");
            let t = texts.get(&m.id).unwrap_or(&english[&m.id]);
            let rtl = *rtl && has_words(t);
            if *tag == "en" && !m.comment.is_empty() {
                let _ = writeln!(x, "    <!-- {} -->", m.comment.replace("--", "–"));
            }
            match t {
                Text::Single(p) => {
                    let s = android(p, &m.vars, rtl);
                    let extra = if m.vars.is_empty() && s.contains('%') { " formatted=\"false\"" } else { "" };
                    let _ = writeln!(x, "    <string name=\"{name}\"{extra}>{s}</string>");
                }
                Text::Plural(forms) => {
                    let _ = writeln!(x, "    <plurals name=\"{name}\">");
                    for c in cats.iter() {
                        let p = forms.get(*c).or_else(|| forms.get("other")).expect("an other variant");
                        let _ = writeln!(x, "        <item quantity=\"{c}\">{}</item>", android(p, &m.vars, rtl));
                    }
                    let _ = writeln!(x, "    </plurals>");
                }
            }
        }
        x.push_str("</resources>\n");
        let dir = if *tag == "en" { res.join("values") } else { res.join(format!("values-{qualifier}")) };
        write(&dir.join("strings.xml"), &x);
    }
    let mut lc = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Made by scripts/mobile-strings.sh: the languages the app is in, for the system's per-app language setting; don't edit. -->\n<locale-config xmlns:android=\"http://schemas.android.com/apk/res/android\">\n");
    // Android's own codes, as the resource folders name them: Indonesian is `in` there, and a
    // locale config saying `id` leaves its folder out (lint's UnusedTranslation); the system
    // takes either for the other.
    for (tag, ..) in &all {
        let tag = if *tag == "id" { "in" } else { tag };
        let _ = writeln!(lc, "    <locale android:name=\"{tag}\" />");
    }
    lc.push_str("</locale-config>\n");
    write(&res.join("xml/locales_config.xml"), &lc);

    // iOS: the catalog, in Xcode's own layout (sorted keys, "key" : value), so Xcode leaves it be.
    let mut strings = Json::Obj(BTreeMap::new());
    let mut plist = Json::Obj(BTreeMap::new());
    for m in &messages {
        let mut locs = BTreeMap::new();
        for (tag, _, rtl, cats, texts) in &all {
            let t = texts.get(&m.id).unwrap_or(&english[&m.id]);
            let rtl = *rtl && has_words(t);
            let unit = |v: String| obj([("stringUnit", obj([("state", Json::Str("translated".into())), ("value", Json::Str(v))]))]);
            let loc = match t {
                Text::Single(p) => unit(ios(p, &m.vars, rtl, None)),
                Text::Plural(forms) => {
                    let sel = m.selector.as_ref().expect("a selector");
                    let arg = m.vars.iter().position(|v| v == sel).expect("the selector's a variable") + 1;
                    let mut plural = BTreeMap::new();
                    for c in cats.iter() {
                        let p = forms.get(*c).or_else(|| forms.get("other")).expect("an other variant");
                        plural.insert(c.to_string(), unit(ios(p, &m.vars, rtl, Some(sel))));
                    }
                    let sub = obj([("argNum", Json::Num(arg)), ("formatSpecifier", Json::Str("lld".into())), ("variations", obj([("plural", Json::Obj(plural))]))]);
                    let mut o = match unit(format!("%#@{sel}@")) {
                        Json::Obj(o) => o,
                        _ => unreachable!(),
                    };
                    o.insert("substitutions".into(), obj([(sel.as_str(), sub)]));
                    Json::Obj(o)
                }
            };
            locs.insert(tag.to_string(), loc);
        }
        let entry = obj([("comment", Json::Str(m.comment.clone())), ("extractionState", Json::Str("manual".into())), ("localizations", Json::Obj(locs))]);
        if let Some((_, key)) = PLIST.iter().find(|(id, _)| *id == m.id)
            && let Json::Obj(s) = &mut plist
        {
            s.insert(key.to_string(), entry.clone());
        }
        if let Json::Obj(s) = &mut strings {
            s.insert(m.id.clone(), entry);
        }
    }
    let catalog = obj([("sourceLanguage", Json::Str("en".into())), ("strings", strings), ("version", Json::Str("1.0".into()))]);
    let mut out = String::new();
    catalog.write(&mut out, 0);
    out.push('\n');
    let ios_dir = root.join("apps/ios/Sources");
    write(&ios_dir.join("Localizable.xcstrings"), &out);
    // Info.plist's words (the camera's question), keyed by their Info.plist keys.
    let mut out = String::new();
    obj([("sourceLanguage", Json::Str("en".into())), ("strings", plist), ("version", Json::Str("1.0".into()))]).write(&mut out, 0);
    out.push('\n');
    write(&ios_dir.join("InfoPlist.xcstrings"), &out);

    let mut sw = String::from("// The mobile apps' words, from crates/i18n/locales (en.ftl's mobile-* and shared messages and\n// their translations), made by scripts/mobile-strings.sh with Localizable.xcstrings; don't edit.\n\nimport Foundation\n\nenum Strings {\n    /// The language the app shows (its per-app setting, else the system's): plurals and numbers\n    /// follow it, not the region's locale. Its digits: the numbering system the person chose\n    /// (Language & Region ▸ Numbers, the current locale's own numbers keyword), else CLDR's default\n    /// for each of the apps' languages, Latin (Arabic's too, since CLDR 46, as the desktop and\n    /// Android write them; Apple's data still gives Arabic Arabic-Indic digits).\n    static let locale = Locale(identifier: (Bundle.main.preferredLocalizations.first ?? \"en\") + \"@numbers=\" + (Locale.Components(locale: .current).numberingSystem?.identifier ?? \"latn\"))\n\n");
    for m in &messages {
        let name = camel(m.id.trim_start_matches("mobile-"));
        if !m.comment.is_empty() {
            let _ = writeln!(sw, "    /// {}", m.comment);
        }
        let key = &m.id;
        if m.vars.is_empty() {
            let _ = writeln!(sw, "    static var {name}: String {{ NSLocalizedString(\"{key}\", comment: \"\") }}");
        } else {
            let params: Vec<String> = m.vars.iter().map(|v| format!("_ {}: {}", camel(v), if NUMBERS.contains(&v.as_str()) { "Int" } else { "String" })).collect();
            let args: Vec<String> = m.vars.iter().map(|v| camel(v)).collect();
            let _ = writeln!(sw, "    static func {name}({}) -> String {{\n        String(format: NSLocalizedString(\"{key}\", comment: \"\"), locale: locale, {})\n    }}", params.join(", "), args.join(", "));
        }
    }
    sw.push_str("}\n");
    write(&ios_dir.join("Support/Strings.swift"), &sw);
}

fn write(path: &Path, s: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    if std::fs::read_to_string(path).ok().as_deref() != Some(s) {
        std::fs::write(path, s).unwrap();
        println!("wrote {}", path.display());
    }
}

fn walk(p: &Pattern<&str>, vars: &mut Vec<String>, selector: &mut Option<String>) {
    for el in &p.elements {
        if let PatternElement::Placeable { expression } = el {
            match expression {
                Expression::Select { selector: InlineExpression::VariableReference { id }, variants } => {
                    *selector = Some(id.name.to_string());
                    add(vars, id.name);
                    for v in variants {
                        walk(&v.value, vars, selector);
                    }
                }
                Expression::Inline(InlineExpression::VariableReference { id }) => add(vars, id.name),
                _ => {}
            }
        }
    }
}

fn add(vars: &mut Vec<String>, v: &str) {
    if !vars.iter().any(|x| x == v) {
        vars.push(v.to_string());
    }
}

fn pieces(p: &Pattern<&str>) -> Vec<Piece> {
    let mut out = Vec::new();
    for el in &p.elements {
        match el {
            PatternElement::TextElement { value } => out.push(Piece::Lit(value.to_string())),
            PatternElement::Placeable { expression: Expression::Inline(InlineExpression::VariableReference { id }) } => out.push(Piece::Var(id.name.to_string())),
            PatternElement::Placeable { expression: Expression::Inline(InlineExpression::StringLiteral { value }) } => out.push(Piece::Lit(fluent_syntax::unicode::unescape_unicode_to_string(value).into_owned())),
            _ => {}
        }
    }
    out
}

fn text(p: &Pattern<&str>, selector: &Option<String>) -> Text {
    if selector.is_none() {
        return Text::Single(pieces(p));
    }
    let mut forms = BTreeMap::new();
    for el in &p.elements {
        if let PatternElement::Placeable { expression: Expression::Select { variants, .. } } = el {
            for v in variants {
                if let VariantKey::Identifier { name } = &v.key {
                    forms.insert(name.to_string(), pieces(&v.value));
                }
            }
        }
    }
    Text::Plural(forms)
}

/// Whether a text has letters of its own (a right-to-left one isolates its variables only then).
fn has_words(t: &Text) -> bool {
    let lit = |p: &Vec<Piece>| p.iter().any(|x| matches!(x, Piece::Lit(s) if s.chars().any(char::is_alphabetic)));
    match t {
        Text::Single(p) => lit(p),
        Text::Plural(f) => f.values().any(lit),
    }
}

fn isolate(rtl: bool, s: String) -> String {
    if rtl { format!("\u{2068}{s}\u{2069}") } else { s }
}

fn android(p: &[Piece], vars: &[String], rtl: bool) -> String {
    let mut s = String::new();
    for x in p {
        match x {
            Piece::Lit(t) => {
                for (i, c) in t.chars().enumerate() {
                    match c {
                        '&' => s.push_str("&amp;"),
                        '<' => s.push_str("&lt;"),
                        '\'' => s.push_str("\\'"),
                        '"' => s.push_str("\\\""),
                        '\\' => s.push_str("\\\\"),
                        '\n' => s.push_str("\\n"),
                        '%' if !vars.is_empty() => s.push_str("%%"),
                        '@' | '?' if i == 0 && s.is_empty() => {
                            s.push('\\');
                            s.push(c);
                        }
                        c => s.push(c),
                    }
                }
            }
            Piece::Var(v) => {
                let n = vars.iter().position(|x| x == v).unwrap() + 1;
                let ty = if NUMBERS.contains(&v.as_str()) { 'd' } else { 's' };
                s.push_str(&isolate(rtl, format!("%{n}${ty}")));
            }
        }
    }
    s
}

fn ios(p: &[Piece], vars: &[String], rtl: bool, selector: Option<&String>) -> String {
    let mut s = String::new();
    for x in p {
        match x {
            Piece::Lit(t) => s.push_str(&t.replace('%', "%%")),
            Piece::Var(v) if Some(v) == selector => s.push_str(&isolate(rtl, "%arg".into())),
            // Foundation isolates an object argument (%@) in right-to-left text itself.
            Piece::Var(v) if !NUMBERS.contains(&v.as_str()) => {
                let n = vars.iter().position(|x| x == v).unwrap() + 1;
                s.push_str(&format!("%{n}$@"));
            }
            Piece::Var(v) => {
                let n = vars.iter().position(|x| x == v).unwrap() + 1;
                s.push_str(&isolate(rtl, format!("%{n}$lld")));
            }
        }
    }
    s
}

fn camel(s: &str) -> String {
    let mut out = String::new();
    for (i, w) in s.split('-').enumerate() {
        let mut c = w.chars();
        if let Some(f) = c.next() {
            if i == 0 { out.push(f) } else { out.extend(f.to_uppercase()) }
            out.extend(c);
        }
    }
    out
}

#[derive(Clone)]
enum Json {
    Str(String),
    Num(usize),
    Obj(BTreeMap<String, Json>),
}

fn obj<const N: usize>(items: [(&str, Json); N]) -> Json {
    Json::Obj(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

impl Json {
    fn write(&self, out: &mut String, depth: usize) {
        match self {
            Json::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        c if (c as u32) < 0x20 => {
                            let _ = write!(out, "\\u{:04x}", c as u32);
                        }
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Json::Num(n) => {
                let _ = write!(out, "{n}");
            }
            Json::Obj(m) => {
                out.push_str("{\n");
                for (i, (k, v)) in m.iter().enumerate() {
                    out.push_str(&"  ".repeat(depth + 1));
                    Json::Str(k.clone()).write(out, depth + 1);
                    out.push_str(" : ");
                    v.write(out, depth + 1);
                    out.push_str(if i + 1 < m.len() { ",\n" } else { "\n" });
                }
                out.push_str(&"  ".repeat(depth));
                out.push('}');
            }
        }
    }
}