//! Compiles `locales/<tag>.ftl` (Fluent) into static tables, so nothing is parsed at run time.
//! Fluent's format, which translators' tools read, without its runtime (a parser, a hash lookup
//! and allocations per message); not rune-i18n (JSON catalogs and ICU4X data built at run time,
//! and a Rune dependency the mobile apps can't take), nor gettext (English strings as the keys,
//! so a reworded English string is a new message in every language).
//!
//! `en.ftl` is the source: its messages are the ids (one function each in `t`, named after the
//! id), their variables the functions' parameters (in the order the English first uses them:
//! `Page { $page } of { $count }` is `page_of(page, count)`). Every other file
//! translates it. Per language the build writes one text blob and the end offset of each
//! message in it, so a lookup is one slice and switching language is one index.
//!
//! The Fluent used here is a subset: text, `{ $variable }`, string literals (`{ "{" }`) and one
//! `{ $count -> [one] … *[other] … }` per message selecting on CLDR plural categories. Anything
//! else in `en.ftl` fails the build. In a translation it's reported (`PROBLEMS`, a warning and a
//! failing test) and the message shows in English; a translation that doesn't parse (a stray line,
//! a merge conflict's markers) fails the build. A message the translation lacks shows in English
//! too, with a build warning only (`MISSING`): new English lands before its translations, and
//! scripts/guardrails.sh fails until every locale has it.

use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement, VariantKey};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

/// CLDR's plural categories, in the order the runtime indexes them.
const CATEGORIES: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];

/// What the build knows about each language it accepts: its plural rule (`plural::Rule`) and the
/// categories that rule gives whole numbers, whether it reads right to left, the decimal
/// separator and the clock (`Clock`), all from CLDR. A new language needs a line here.
struct Known {
    tag: &'static str,
    rule: &'static str,
    categories: &'static [&'static str],
    rtl: bool,
    decimal: char,
    clock: &'static str,
}

const ONE: &[&str] = &["one", "other"];
const ONE_MANY: &[&str] = &["one", "many", "other"];
const OTHER: &[&str] = &["other"];

const KNOWN: &[Known] = &[
    Known { tag: "en", rule: "One", categories: ONE, rtl: false, decimal: '.', clock: r#"Clock::H12 { am: "AM", pm: "PM", before: false, space: true }"# },
    Known { tag: "ar", rule: "Arabic", categories: &["zero", "one", "two", "few", "many", "other"], rtl: true, decimal: '.', clock: r#"Clock::H12 { am: "ص", pm: "م", before: false, space: true }"# },
    Known { tag: "de", rule: "One", categories: ONE, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "es", rule: "OneMany", categories: ONE_MANY, rtl: false, decimal: ',', clock: "Clock::H24 { pad: false, sep: ':' }" },
    Known { tag: "fr", rule: "ZeroOneMany", categories: ONE_MANY, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "hi", rule: "ZeroOne", categories: ONE, rtl: false, decimal: '.', clock: r#"Clock::H12 { am: "am", pm: "pm", before: false, space: true }"# },
    Known { tag: "id", rule: "Other", categories: OTHER, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: '.' }" },
    Known { tag: "it", rule: "OneMany", categories: ONE_MANY, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "ja", rule: "Other", categories: OTHER, rtl: false, decimal: '.', clock: "Clock::H24 { pad: false, sep: ':' }" },
    Known { tag: "ko", rule: "Other", categories: OTHER, rtl: false, decimal: '.', clock: r#"Clock::H12 { am: "오전", pm: "오후", before: true, space: true }"# },
    Known { tag: "pt-BR", rule: "ZeroOneMany", categories: ONE_MANY, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "ru", rule: "Russian", categories: &["one", "few", "many", "other"], rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "tr", rule: "One", categories: ONE, rtl: false, decimal: ',', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "zh-Hans", rule: "Other", categories: OTHER, rtl: false, decimal: '.', clock: "Clock::H24 { pad: true, sep: ':' }" },
    Known { tag: "zh-Hant", rule: "Other", categories: OTHER, rtl: false, decimal: '.', clock: r#"Clock::H12 { am: "上午", pm: "下午", before: true, space: false }"# },
];

/// The pseudo-language (feature `pseudo`): English's rules.
const PSEUDO: Known = Known { tag: "en-XA", rule: "One", categories: ONE, rtl: false, decimal: '.', clock: "Clock::H24 { pad: true, sep: ':' }" };

/// The id each file must have: the language's name in itself, for the Language setting.
const NAME_ID: &str = "language-name";

/// One English message: its id, comment and variables, and its selector if it's a plural.
struct Message {
    id: String,
    comment: String,
    params: Vec<String>,
    selector: Option<String>,
}

/// One language's text for one message: a template, or one per plural category.
enum Text {
    Single(String),
    Plural([String; 6]),
}

/// The byte standing for variable `i` in a template, filled in at run time: a control character
/// no interface text has, and never part of another character's UTF-8.
fn marker(i: usize) -> char {
    char::from(0x10 + i as u8)
}

fn main() {
    let dir = Path::new("locales");
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-changed=build.rs");
    let read = |tag: &str| std::fs::read_to_string(dir.join(format!("{tag}.ftl"))).unwrap_or_else(|e| panic!("locales/{tag}.ftl: {e}"));

    let source = read("en");
    let english = parse_english(&source);
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .expect("locales/")
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".ftl").map(str::to_owned))
        .collect();
    files.sort();
    for tag in &files {
        assert!(KNOWN.iter().any(|k| k.tag == tag), "locales/{tag}.ftl: add {tag}'s plural rule, direction, decimal separator and clock to KNOWN in build.rs");
    }

    let mut problems: Vec<(String, String, String)> = Vec::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    let en_known = &KNOWN[0];
    let res = fluent_syntax::parser::parse(source.as_str()).ok().unwrap();
    let en_texts: Vec<Text> = english.iter().map(|m| lower_for(find(&res, &m.id).unwrap(), m, en_known).unwrap_or_else(|e| panic!("en.ftl: {}: {e}", m.id))).collect();
    let mut langs: Vec<(&Known, Vec<Text>)> = Vec::new();
    for tag in files.iter().filter(|t| *t != "en") {
        let known = KNOWN.iter().find(|k| k.tag == tag).unwrap();
        let texts = translate(&english, &en_texts, &read(tag), known, &mut problems, &mut missing);
        langs.push((known, texts));
    }
    // English first, then by each language's name in itself: Latin scripts, Cyrillic, Arabic,
    // Devanagari, Hangul, then CJK, the order their code points give.
    let name_at = english.iter().position(|m| m.id == NAME_ID).expect("en.ftl names the language (language-name)");
    langs.sort_by_key(|(_, texts)| match &texts[name_at] {
        Text::Single(s) => s.to_lowercase(),
        Text::Plural(_) => panic!("{NAME_ID} is plain text"),
    });
    langs.insert(0, (en_known, en_texts));
    if std::env::var_os("CARGO_FEATURE_PSEUDO").is_some() {
        let texts = langs[0].1.iter().map(pseudo).collect();
        langs.push((&PSEUDO, texts));
    }
    for (lang, id, what) in &problems {
        println!("cargo:warning=locales/{lang}.ftl: {id}: {what} (shown in English)");
    }
    for (lang, id) in &missing {
        println!("cargo:warning=locales/{lang}.ftl: {id} missing (shown in English)");
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("strings.rs");
    std::fs::write(out, generate(&english, &langs, &problems, &missing)).unwrap();
}

fn parse_english(source: &str) -> Vec<Message> {
    let res = match fluent_syntax::parser::parse(source) {
        Ok(r) => r,
        Err((_, errors)) => panic!("locales/en.ftl doesn't parse: {}", errors.iter().map(|e| format!("{:?} at byte {}", e.kind, e.pos.start)).collect::<Vec<_>>().join("; ")),
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in &res.body {
        match entry {
            Entry::Message(m) => {
                let id = m.id.name.to_owned();
                assert!(seen.insert(id.clone()), "en.ftl: {id} twice");
                assert!(m.attributes.is_empty(), "en.ftl: {id}: attributes aren't supported");
                let pattern = m.value.as_ref().unwrap_or_else(|| panic!("en.ftl: {id} has no value"));
                let mut params = Vec::new();
                let mut selectors = Vec::new();
                walk(pattern, &mut params, &mut selectors).unwrap_or_else(|e| panic!("en.ftl: {id}: {e}"));
                assert!(params.len() <= 16, "en.ftl: {id}: at most 16 variables");
                ident(&id);
                let comment = m.comment.as_ref().map(|c| c.content.join(" ")).unwrap_or_default();
                out.push(Message { id, comment, params, selector: selectors.pop() });
            }
            Entry::Term(t) => panic!("en.ftl: -{}: terms aren't supported", t.id.name),
            Entry::Junk { content } => panic!("en.ftl doesn't parse here: {content}"),
            _ => {}
        }
    }
    out
}

/// The variables a pattern uses, in the order it first uses them, and the variable it selects
/// on; an error for what the subset doesn't have.
fn walk(p: &Pattern<&str>, vars: &mut Vec<String>, selectors: &mut Vec<String>) -> Result<(), String> {
    for el in &p.elements {
        if let PatternElement::Placeable { expression } = el {
            expr(expression, vars, selectors, false)?;
        }
    }
    Ok(())
}

fn expr(e: &Expression<&str>, vars: &mut Vec<String>, selectors: &mut Vec<String>, nested: bool) -> Result<(), String> {
    match e {
        Expression::Select { selector, variants } => {
            let InlineExpression::VariableReference { id } = selector else { return Err("a select must select on a variable".into()) };
            if nested || !selectors.is_empty() {
                return Err("one select per message, not inside another".into());
            }
            selectors.push(id.name.to_owned());
            add(vars, id.name);
            for v in variants {
                match &v.key {
                    VariantKey::Identifier { name } if CATEGORIES.contains(name) => {}
                    VariantKey::Identifier { name } => return Err(format!("[{name}] isn't a CLDR plural category (zero, one, two, few, many, other)")),
                    VariantKey::NumberLiteral { value } => return Err(format!("[{value}]: use the plural categories, not numbers")),
                }
                for el in &v.value.elements {
                    if let PatternElement::Placeable { expression } = el {
                        expr(expression, vars, selectors, true)?;
                    }
                }
            }
            Ok(())
        }
        Expression::Inline(InlineExpression::VariableReference { id }) => {
            add(vars, id.name);
            Ok(())
        }
        Expression::Inline(InlineExpression::StringLiteral { .. } | InlineExpression::NumberLiteral { .. }) => Ok(()),
        Expression::Inline(InlineExpression::Placeable { expression }) => expr(expression, vars, selectors, nested),
        Expression::Inline(InlineExpression::FunctionReference { id, .. }) => Err(format!("functions ({}) aren't supported", id.name)),
        Expression::Inline(InlineExpression::MessageReference { id, .. }) => Err(format!("message references ({}) aren't supported", id.name)),
        Expression::Inline(InlineExpression::TermReference { id, .. }) => Err(format!("terms (-{}) aren't supported", id.name)),
    }
}

fn add(vars: &mut Vec<String>, name: &str) {
    if !vars.iter().any(|v| v == name) {
        vars.push(name.to_owned());
    }
}

/// A pattern as the template for one plural category (`None`: not a plural): its text, and each
/// variable as its marker, isolated from the text around it in a right-to-left language.
fn lower(p: &Pattern<&str>, params: &[String], category: Option<&str>, rtl: bool, out: &mut String) -> Result<(), String> {
    for el in &p.elements {
        match el {
            PatternElement::TextElement { value } => out.push_str(value),
            PatternElement::Placeable { expression } => lower_expr(expression, params, category, rtl, out)?,
        }
    }
    Ok(())
}

fn lower_expr(e: &Expression<&str>, params: &[String], category: Option<&str>, rtl: bool, out: &mut String) -> Result<(), String> {
    match e {
        Expression::Select { variants, .. } => {
            let Some(category) = category else { return Err("a select in a message that isn't a plural in English".into()) };
            let v = variants
                .iter()
                .find(|v| matches!(&v.key, VariantKey::Identifier { name } if *name == category))
                .or_else(|| variants.iter().find(|v| v.default))
                .ok_or("a select without a default variant")?;
            lower(&v.value, params, None, rtl, out)
        }
        Expression::Inline(InlineExpression::VariableReference { id }) => {
            let i = params.iter().position(|p| p == id.name).ok_or_else(|| format!("${} isn't a variable of the English message", id.name))?;
            if rtl {
                out.push('\u{2068}');
            }
            out.push(marker(i));
            if rtl {
                out.push('\u{2069}');
            }
            Ok(())
        }
        Expression::Inline(InlineExpression::StringLiteral { value }) => {
            out.push_str(&fluent_syntax::unicode::unescape_unicode_to_string(value));
            Ok(())
        }
        Expression::Inline(InlineExpression::NumberLiteral { value }) => {
            out.push_str(value);
            Ok(())
        }
        Expression::Inline(InlineExpression::Placeable { expression }) => lower_expr(expression, params, category, rtl, out),
        Expression::Inline(_) => Err("only variables and literals are supported".into()),
    }
}

fn find<'r, 's>(res: &'r fluent_syntax::ast::Resource<&'s str>, id: &str) -> Option<&'r Pattern<&'s str>> {
    res.body.iter().find_map(|e| match e {
        Entry::Message(m) if m.id.name == id => m.value.as_ref(),
        _ => None,
    })
}

/// A message's pattern in one language as its templates: one per plural category the language
/// has (the other slots stay empty), or one.
fn lower_for(p: &Pattern<&str>, m: &Message, known: &Known) -> Result<Text, String> {
    // Variables are isolated inside right-to-left words; a message of none (`{ $percent }%`)
    // reads as its number does, and an isolate would turn it round (`%203`).
    let rtl = known.rtl && has_words(p);
    match &m.selector {
        None => {
            let mut s = String::new();
            lower(p, &m.params, None, rtl, &mut s)?;
            Ok(Text::Single(s))
        }
        Some(_) => {
            let mut forms: [String; 6] = Default::default();
            for (i, c) in CATEGORIES.iter().enumerate() {
                if known.categories.contains(c) {
                    lower(p, &m.params, Some(c), rtl, &mut forms[i])?;
                }
            }
            Ok(Text::Plural(forms))
        }
    }
}

/// Whether a pattern has letters of its own, not only variables, digits and signs.
fn has_words(p: &Pattern<&str>) -> bool {
    p.elements.iter().any(|el| match el {
        PatternElement::TextElement { value } => value.chars().any(char::is_alphabetic),
        PatternElement::Placeable { expression: Expression::Select { variants, .. } } => variants.iter().any(|v| has_words(&v.value)),
        PatternElement::Placeable { .. } => false,
    })
}

/// The variables a message's templates fill in.
fn used(t: &Text) -> BTreeSet<usize> {
    let all: Vec<&str> = match t {
        Text::Single(s) => vec![s.as_str()],
        Text::Plural(f) => f.iter().map(String::as_str).collect(),
    };
    all.iter().flat_map(|s| s.bytes()).filter(|b| (0x10..0x20).contains(b)).map(|b| (b - 0x10) as usize).collect()
}

/// A translation's texts: English where it has none, or one that doesn't fit the English.
fn translate(english: &[Message], en: &[Text], source: &str, known: &Known, problems: &mut Vec<(String, String, String)>, missing: &mut Vec<(String, String)>) -> Vec<Text> {
    let tag = known.tag;
    let res = match fluent_syntax::parser::parse(source) {
        Ok(r) => r,
        Err((_, errors)) => {
            let line = |at: usize| source[..at.min(source.len())].matches('\n').count() + 1;
            panic!("locales/{tag}.ftl doesn't parse: {}", errors.iter().map(|e| format!("line {}: {:?}", line(e.pos.start), e.kind)).collect::<Vec<_>>().join("; "));
        }
    };
    for e in &res.body {
        if let Entry::Message(m) = e
            && !english.iter().any(|en| en.id == m.id.name)
        {
            problems.push((tag.into(), m.id.name.into(), "not in en.ftl".into()));
        }
    }
    english
        .iter()
        .zip(en)
        .map(|(m, en_text)| {
            // Isolated, so an English sentence keeps its own order inside right-to-left text.
            let iso = |s: &str| if known.rtl && !s.is_empty() { format!("\u{2066}{s}\u{2069}") } else { s.to_owned() };
            let fallback = || match en_text {
                Text::Single(s) => Text::Single(iso(s)),
                Text::Plural(f) => {
                    // English has one and other; this language's other categories take other's.
                    let mut forms: [String; 6] = Default::default();
                    for (i, c) in CATEGORIES.iter().enumerate() {
                        if known.categories.contains(c) {
                            forms[i] = iso(if f[i].is_empty() { &f[5] } else { &f[i] });
                        }
                    }
                    Text::Plural(forms)
                }
            };
            let Some(p) = find(&res, &m.id) else {
                missing.push((tag.into(), m.id.clone()));
                return fallback();
            };
            let mut vars = Vec::new();
            let mut selectors = Vec::new();
            if let Err(e) = walk(p, &mut vars, &mut selectors) {
                problems.push((tag.into(), m.id.clone(), e));
                return fallback();
            }
            if let Some(s) = selectors.first()
                && m.selector.as_ref() != Some(s)
            {
                problems.push((tag.into(), m.id.clone(), format!("selects on ${s}, which English doesn't")));
                return fallback();
            }
            match lower_for(p, m, known) {
                Ok(t) if used(&t) != used(en_text) => {
                    let names = |set: BTreeSet<usize>| set.into_iter().map(|i| format!("${}", m.params[i])).collect::<Vec<_>>().join(", ");
                    problems.push((tag.into(), m.id.clone(), format!("uses [{}] where English uses [{}]", names(used(&t)), names(used(en_text)))));
                    fallback()
                }
                Ok(t) => t,
                Err(e) => {
                    problems.push((tag.into(), m.id.clone(), e));
                    fallback()
                }
            }
        })
        .collect()
}

/// English accented and made longer, markers kept: `Open…` reads `[Öƥéñ… ··]`.
fn pseudo(t: &Text) -> Text {
    fn one(s: &str) -> String {
        if s.is_empty() {
            return String::new();
        }
        const FROM: &str = "aceinosuyzACEINOSUYZ";
        const TO: [char; 20] = ['á', 'ç', 'é', 'î', 'ñ', 'ö', 'š', 'ü', 'ý', 'ž', 'Á', 'Ç', 'É', 'Î', 'Ñ', 'Ö', 'Š', 'Ü', 'Ý', 'Ž'];
        let mut out = String::from("[");
        let mut letters = 0;
        for c in s.chars() {
            out.push(FROM.find(c).map_or(c, |i| TO[i]));
            letters += usize::from(c.is_alphabetic());
        }
        // Two fifths longer, as German and Russian often are, short words more.
        out.push(' ');
        out.extend(std::iter::repeat_n('·', (letters * 2).div_ceil(5).max(2)));
        out.push(']');
        out
    }
    match t {
        Text::Single(s) => Text::Single(one(s)),
        Text::Plural(f) => Text::Plural(f.clone().map(|s| one(&s))),
    }
}

/// The message's function: its id with `-` as `_`.
fn ident(id: &str) -> String {
    assert!(id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "en.ftl: {id}: ids are lowercase words joined by -");
    let name = id.replace('-', "_");
    const KEYWORDS: &[&str] = &["as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "async", "await", "dyn"];
    assert!(!KEYWORDS.contains(&name.as_str()), "en.ftl: {id} is a Rust keyword");
    name
}

/// A Rust name for a Fluent variable.
fn ident_var(v: &str) -> String {
    let s = v.replace('-', "_");
    if ["type", "in", "ref", "self", "fn", "mod", "use"].contains(&s.as_str()) { format!("{s}_") } else { s }
}

/// A template as the docs show it: markers as `{ $name }`.
fn show(s: &str, params: &[String]) -> String {
    s.chars()
        .map(|c| match c as u32 {
            b @ 0x10..0x20 => format!("{{ ${} }}", params[(b - 0x10) as usize]),
            _ => c.to_string(),
        })
        .collect()
}

fn generate(english: &[Message], langs: &[(&Known, Vec<Text>)], problems: &[(String, String, String)], missing: &[(String, String)]) -> String {
    let count = english.len();
    let plurals: Vec<usize> = english.iter().enumerate().filter(|(_, m)| m.selector.is_some()).map(|(i, _)| i).collect();
    let slots = count + 6 * plurals.len();
    let mut out = String::from("// Generated by build.rs from locales/*.ftl. Do not edit.\n\n");
    let _ = writeln!(out, "/// Every message's and plural form's place in a language's table.\nconst SLOTS: usize = {slots};\n");

    out.push_str("/// The interface's messages in the current language: one function per message in `locales/en.ftl`.\n");
    out.push_str("pub mod t {\n    #[allow(unused_imports)]\n    use core::fmt::Display;\n");
    for (i, m) in english.iter().enumerate() {
        let doc = match &langs[0].1[i] {
            Text::Single(s) => show(s, &m.params),
            Text::Plural(f) => format!("{} | {}", show(&f[1], &m.params), show(&f[5], &m.params)),
        };
        let _ = writeln!(out, "\n    /// “{}”", doc.replace('\n', " "));
        if !m.comment.is_empty() {
            let _ = writeln!(out, "    ///\n    /// {}", m.comment);
        }
        let name = ident(&m.id);
        let args: Vec<String> = m.params.iter().map(|p| if m.selector.as_ref() == Some(p) { format!("{}: u64", ident_var(p)) } else { format!("{}: impl Display", ident_var(p)) }).collect();
        let refs: Vec<String> = m.params.iter().map(|p| format!("&{}", ident_var(p))).collect();
        let text = match &m.selector {
            None => format!("crate::text({i})"),
            Some(sel) => format!("crate::plural({}, {})", count + 6 * plurals.iter().position(|&p| p == i).unwrap(), ident_var(sel)),
        };
        if m.params.is_empty() {
            let _ = writeln!(out, "    #[inline]\n    pub fn {name}() -> &'static str {{\n        {text}\n    }}");
        } else {
            let _ = writeln!(out, "    #[inline]\n    pub fn {name}({}) -> String {{\n        crate::fill({text}, &[{}])\n    }}", args.join(", "), refs.join(", "));
        }
    }
    out.push_str("}\n\n");

    out.push_str("/// The messages without variables as values (`Msg`), for tables that need their English too.\npub mod msg {\n    use crate::Msg;\n");
    for (i, m) in english.iter().enumerate().filter(|(_, m)| m.params.is_empty()) {
        let _ = writeln!(out, "    pub const {}: Msg = Msg({i});", ident(&m.id).to_uppercase());
    }
    out.push_str("}\n\n");

    let name_at = english.iter().position(|m| m.id == NAME_ID).expect("en.ftl names the language (language-name)");
    // Each language's name in itself, straight from its compiled table: Settings' Language menu
    // lists every language before any of their blobs is fetched in the browser.
    let names: Vec<String> = langs
        .iter()
        .map(|(_, texts)| match &texts[name_at] {
            Text::Single(s) => s.clone(),
            Text::Plural(_) => panic!("{NAME_ID} is plain text"),
        })
        .collect();
    // English alone is always in the module. In the browser the other languages' text and ends
    // arrive as blobs beside it (crates/i18n/src/lib.rs, install_locale): fourteen blobs kept in
    // app_bg.wasm would be about 850 KB the host counts against its 25 MiB file limit.
    for (k, (_, texts)) in langs.iter().enumerate() {
        let mut text = String::new();
        let mut ends: Vec<u32> = Vec::with_capacity(slots);
        let mut push = |s: &str| {
            text.push_str(s);
            ends.push(text.len() as u32);
        };
        for t in texts {
            push(match t {
                Text::Single(s) => s,
                Text::Plural(_) => "",
            });
        }
        for &p in &plurals {
            let Text::Plural(forms) = &texts[p] else { unreachable!() };
            forms.iter().for_each(|f| push(f));
        }
        if k == 0 {
            let _ = writeln!(out, "static TEXT_0: &str = {text:?};\nstatic ENDS_0: [u32; SLOTS] = {ends:?};\n");
        } else {
            let _ = writeln!(out, "#[cfg(not(target_arch = \"wasm32\"))]\nstatic TEXT_{k}: &str = {text:?};\n#[cfg(not(target_arch = \"wasm32\"))]\nstatic ENDS_{k}: [u32; SLOTS] = {ends:?};\n");
        }
    }
    let _ = writeln!(out, "/// How many languages this build has: the length of `LANGS` and `LOADED`.\nconst LANGS_LEN: usize = {};\n", langs.len());
    out.push_str("#[cfg(not(target_arch = \"wasm32\"))]\nstatic LANGS: [Lang; LANGS_LEN] = [\n");
    for (k, (known, _)) in langs.iter().enumerate() {
        let _ = writeln!(out, "    Lang {{ index: {k}, tag: {:?}, name: {:?}, rtl: {}, text: TEXT_{k}, ends: &ENDS_{k}, rule: plural::Rule::{}, decimal: {:?}, clock: {} }},", known.tag, names[k], known.rtl, known.rule, known.decimal, known.clock);
    }
    out.push_str("];\n\n");
    out.push_str("#[cfg(target_arch = \"wasm32\")]\nstatic LANGS: [Lang; LANGS_LEN] = [\n");
    for (k, (known, _)) in langs.iter().enumerate() {
        let _ = writeln!(out, "    Lang {{ index: {k}, tag: {:?}, name: {:?}, rtl: {}, rule: plural::Rule::{}, decimal: {:?}, clock: {} }},", known.tag, names[k], known.rtl, known.rule, known.decimal, known.clock);
    }
    out.push_str("];\n\n");

    let _ = writeln!(out, "/// Messages a translation lacks (language, id); they show in English.\npub static MISSING: &[(&str, &str)] = &{missing:?};");
    let _ = writeln!(out, "/// Translations that don't fit their English (language, id, what); they show in English.\npub static PROBLEMS: &[(&str, &str, &str)] = &{problems:?};");
    out
}
