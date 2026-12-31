//! Bounded, pure-Rust typographic stylesheet parser, selector matcher, and cascade.

use crate::budget::Limits;
use crate::container::resolve_href;
use crate::ir::{
    BgSize, BorderEdge, BorderStyle, BreakRule, ClearSide, ComputedStyle, Dim, Direction, Display, FloatSide,
    FontFaceRule, FontStyle, Hyphens, ListStyle, Position, TextAlign, TextTransform, VerticalAlign, WhiteSpace,
    NOMINAL_ROOT_PT,
};
use crate::types::Color;
use roxmltree::Node;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

const EPUB_NS: &str = "http://www.idpf.org/2007/ops";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";

/// Maximum distinct class selectors kept per compound selector.
const MAX_COMPOUND_CLASSES: usize = 64;
/// Maximum attribute or pseudo selectors kept per compound selector.
const MAX_COMPOUND_PARTS: usize = 64;
/// Cap on recursive selector-matching work per element and rule.
const MAX_MATCH_STEPS: u32 = 16_384;

/// One parsed author stylesheet.
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    pub font_faces: Vec<FontFaceRule>,
    pub imports: Vec<String>,
}

/// One selector with its declarations.
#[derive(Clone, Debug)]
pub struct StyleRule {
    pub selector: Selector,
    pub specificity: (u16, u16, u16),
    pub order: u32,
    pub decls: Arc<[Declaration]>,
    /// Container path of the stylesheet that produced this rule, used to resolve \`url(...)\`.
    pub base_path: Arc<str>,
}

/// One CSS declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// A parsed CSS selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    parts: Vec<CompoundSelector>,
    combinators: Vec<Combinator>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompoundSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    /// Total class selectors, including repetitions, for specificity.
    class_count: u16,
    attrs: Vec<AttrSelector>,
    pseudos: Vec<Pseudo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttrSelector {
    name: String,
    op: AttrOp,
    value: String,
    case_insensitive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pseudo {
    Root,
    FirstChild,
    LastChild,
    NthChild(i32, i32),
    Link,
    Not(Box<CompoundSelector>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    Adjacent,
    General,
}

trait ResolvedHref {
    fn into_href(self) -> Option<String>;
}

impl ResolvedHref for Option<String> {
    fn into_href(self) -> Option<String> {
        self
    }
}

impl ResolvedHref for String {
    fn into_href(self) -> Option<String> {
        Some(self)
    }
}

impl ResolvedHref for crate::error::Result<String> {
    fn into_href(self) -> Option<String> {
        self.ok()
    }
}

impl ResolvedHref for crate::error::Result<Option<String>> {
    fn into_href(self) -> Option<String> {
        self.ok().flatten()
    }
}

impl ResolvedHref for Option<(String, Option<String>)> {
    fn into_href(self) -> Option<String> {
        self.map(|(path, _fragment)| path)
    }
}

impl ResolvedHref for Option<&str> {
    fn into_href(self) -> Option<String> {
        self.map(str::to_string)
    }
}

/// Return whether \`selector\` matches \`node\`.
pub fn matches_node(selector: &Selector, node: Node<'_, '_>) -> bool {
    let Some(last) = selector.parts.len().checked_sub(1) else {
        return false;
    };
    let mut state = MatchState::default();
    match_chain(selector, last, node, &mut state)
}

#[derive(Default)]
struct MatchState {
    failed: Option<FxHashSet<(usize, roxmltree::NodeId)>>,
    memo_allowed: bool,
    steps: u32,
}

impl MatchState {
    fn remember_failure(&mut self, index: usize, node: Node<'_, '_>) {
        if self.memo_allowed {
            self.failed
                .get_or_insert_default()
                .insert((index, node.id()));
        }
    }
}

fn match_chain(selector: &Selector, index: usize, node: Node<'_, '_>, state: &mut MatchState) -> bool {
    let Some(part) = selector.parts.get(index) else {
        return false;
    };
    if let Some(failed) = &state.failed
        && failed.contains(&(index, node.id()))
    {
        return false;
    }
    if state.steps >= MAX_MATCH_STEPS {
        return false;
    }
    state.steps += 1;
    let matched = if !matches_compound(part, node) {
        false
    } else if index == 0 {
        true
    } else if let Some(comb) = selector.combinators.get(index - 1).copied() {
        match comb {
            Combinator::Descendant => {
                state.memo_allowed = true;
                let mut cur = node.parent_element();
                loop {
                    let Some(parent) = cur else {
                        break false;
                    };
                    if match_chain(selector, index - 1, parent, state) {
                        break true;
                    }
                    if state.steps >= MAX_MATCH_STEPS {
                        break false;
                    }
                    cur = parent.parent_element();
                }
            }
            Combinator::Child => node
                .parent_element()
                .is_some_and(|parent| match_chain(selector, index - 1, parent, state)),
            Combinator::Adjacent => node
                .prev_sibling_element()
                .is_some_and(|sibling| match_chain(selector, index - 1, sibling, state)),
            Combinator::General => {
                state.memo_allowed = true;
                let mut cur = node.prev_sibling_element();
                loop {
                    let Some(sibling) = cur else {
                        break false;
                    };
                    if match_chain(selector, index - 1, sibling, state) {
                        break true;
                    }
                    if state.steps >= MAX_MATCH_STEPS {
                        break false;
                    }
                    cur = sibling.prev_sibling_element();
                }
            }
        }
    } else {
        false
    };
    if !matched {
        state.remember_failure(index, node);
    }
    matched
}

fn matches_compound(part: &CompoundSelector, node: Node<'_, '_>) -> bool {
    if let Some(tag) = &part.tag
        && !node.tag_name().name().eq_ignore_ascii_case(tag)
    {
        return false;
    }
    if let Some(id) = &part.id
        && node.attribute("id") != Some(id.as_str())
    {
        return false;
    }
    if !part.classes.is_empty() {
        let Some(class_attr) = node.attribute("class") else {
            return false;
        };
        for class in &part.classes {
            if !class_attr.split_ascii_whitespace().any(|token| token == class) {
                return false;
            }
        }
    }
    for attr in &part.attrs {
        if !matches_attr(attr, node) {
            return false;
        }
    }
    for pseudo in &part.pseudos {
        if !matches_pseudo(pseudo, node) {
            return false;
        }
    }
    true
}

fn matches_attr(selector: &AttrSelector, node: Node<'_, '_>) -> bool {
    for attr in node.attributes() {
        let local = attr.name();
        let name_matches = if let Some((prefix, local_part)) = selector.name.split_once(':') {
            let ns_matches = if prefix.eq_ignore_ascii_case("epub") {
                attr.namespace() == Some(EPUB_NS)
            } else if prefix.eq_ignore_ascii_case("xml") {
                attr.namespace() == Some(XML_NS)
            } else {
                false
            };
            ns_matches && local.eq_ignore_ascii_case(local_part)
        } else {
            local.eq_ignore_ascii_case(&selector.name)
        };
        if !name_matches {
            continue;
        }
        let actual = attr.value();
        let expected = selector.value.as_str();
        let matched = match selector.op {
            AttrOp::Exists => true,
            AttrOp::Equals => str_eq(actual, expected, selector.case_insensitive),
            AttrOp::Includes => actual
                .split_ascii_whitespace()
                .any(|word| str_eq(word, expected, selector.case_insensitive)),
            AttrOp::DashMatch => {
                str_eq(actual, expected, selector.case_insensitive)
                    || (actual.len() > expected.len()
                        && str_prefix_eq(actual, expected, selector.case_insensitive)
                        && actual.as_bytes().get(expected.len()) == Some(&b'-'))
            }
            AttrOp::Prefix => str_prefix_eq(actual, expected, selector.case_insensitive),
            AttrOp::Suffix => str_suffix_eq(actual, expected, selector.case_insensitive),
            AttrOp::Substring => str_contains(actual, expected, selector.case_insensitive),
        };
        if matched {
            return true;
        }
    }
    false
}

fn str_eq(a: &str, b: &str, ci: bool) -> bool {
    if ci {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn str_prefix_eq(a: &str, prefix: &str, ci: bool) -> bool {
    if ci {
        let Some(head) = a.get(..prefix.len()) else {
            return false;
        };
        head.eq_ignore_ascii_case(prefix)
    } else {
        a.starts_with(prefix)
    }
}

fn str_suffix_eq(a: &str, suffix: &str, ci: bool) -> bool {
    if ci {
        a.len() >= suffix.len()
            && a.get(a.len() - suffix.len()..).is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    } else {
        a.ends_with(suffix)
    }
}

fn str_contains(a: &str, needle: &str, ci: bool) -> bool {
    if ci {
        let lower_a = a.to_ascii_lowercase();
        let lower_n = needle.to_ascii_lowercase();
        lower_a.contains(&lower_n)
    } else {
        a.contains(needle)
    }
}

fn matches_pseudo(pseudo: &Pseudo, node: Node<'_, '_>) -> bool {
    match pseudo {
        Pseudo::Root => node.parent_element().is_none(),
        Pseudo::FirstChild => node.prev_sibling_element().is_none(),
        Pseudo::LastChild => node.next_sibling_element().is_none(),
        Pseudo::NthChild(a, b) => {
            let mut index = 1i32;
            let mut cur = node.prev_sibling_element();
            while let Some(sibling) = cur {
                index = index.saturating_add(1);
                cur = sibling.prev_sibling_element();
            }
            if *a == 0 {
                index == *b
            } else {
                let diff = index - *b;
                diff % *a == 0 && diff / *a >= 0
            }
        }
        Pseudo::Link => node.tag_name().name().eq_ignore_ascii_case("a") && node.attribute("href").is_some(),
        Pseudo::Not(inner) => !matches_compound(inner, node),
    }
}

struct SelParser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> SelParser<'a> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.pos..).and_then(|rest| rest.chars().next())
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eof(&self) -> bool {
        self.pos >= self.s.len()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        self.pos > start
    }

    fn parse_ident(&mut self) -> Option<String> {
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch == '\\' {
                self.bump();
                out.push(self.read_escape()?);
                continue;
            }
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || !ch.is_ascii() {
                self.bump();
                out.push(ch);
            } else {
                break;
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    fn read_escape(&mut self) -> Option<char> {
        let ch = self.peek()?;
        if ch.is_ascii_hexdigit() {
            let mut value = 0u32;
            let mut count = 0usize;
            while count < 6 {
                let Some(next) = self.peek() else {
                    break;
                };
                let Some(digit) = next.to_digit(16) else {
                    break;
                };
                value = value.saturating_mul(16).saturating_add(digit);
                self.bump();
                count += 1;
            }
            if self.peek() == Some(' ') {
                self.bump();
            }
            Some(char::from_u32(value).filter(|c| *c != '\0').unwrap_or('\u{FFFD}'))
        } else {
            self.bump();
            Some(ch)
        }
    }

    fn parse_compound(&mut self) -> Option<CompoundSelector> {
        let mut compound = CompoundSelector {
            tag: None,
            id: None,
            classes: Vec::new(),
            class_count: 0,
            attrs: Vec::new(),
            pseudos: Vec::new(),
        };
        let mut any = false;
        while let Some(ch) = self.peek() {
            match ch {
                '*' => {
                    self.bump();
                    any = true;
                    if self.peek() == Some('|') {
                        self.bump();
                        if let Some(local) = self.parse_ident() {
                            compound.tag = Some(local.to_ascii_lowercase());
                        }
                    }
                }
                '#' => {
                    self.bump();
                    let id = self.parse_ident()?;
                    if compound.id.is_some() {
                        return None;
                    }
                    compound.id = Some(id);
                    any = true;
                }
                '.' => {
                    self.bump();
                    let class = self.parse_ident()?;
                    if !compound.classes.contains(&class) {
                        if compound.classes.len() >= MAX_COMPOUND_CLASSES {
                            return None;
                        }
                        compound.classes.push(class);
                    }
                    compound.class_count = compound.class_count.saturating_add(1);
                    any = true;
                }
                '[' => {
                    if compound.attrs.len() >= MAX_COMPOUND_PARTS {
                        return None;
                    }
                    let attr = self.parse_attr()?;
                    compound.attrs.push(attr);
                    any = true;
                }
                ':' => {
                    if compound.pseudos.len() >= MAX_COMPOUND_PARTS {
                        return None;
                    }
                    if self.s.as_bytes().get(self.pos + 1) == Some(&b':') {
                        return None;
                    }
                    self.bump();
                    let name = self.parse_ident()?;
                    let lower = name.to_ascii_lowercase();
                    let pseudo = match lower.as_str() {
                        "root" => Pseudo::Root,
                        "first-child" => Pseudo::FirstChild,
                        "last-child" => Pseudo::LastChild,
                        "link" | "visited" => Pseudo::Link,
                        "nth-child" => {
                            let arg = self.read_paren_arg()?;
                            let (a, b) = parse_nth(&arg)?;
                            Pseudo::NthChild(a, b)
                        }
                        "not" => {
                            let arg = self.read_paren_arg()?;
                            let trimmed = arg.trim();
                            if trimmed.is_empty() {
                                return None;
                            }
                            let mut inner_parser = SelParser { s: trimmed, pos: 0 };
                            let inner = inner_parser.parse_compound()?;
                            inner_parser.skip_ws();
                            if !inner_parser.eof() {
                                return None;
                            }
                            Pseudo::Not(Box::new(inner))
                        }
                        "before" | "after" | "first-line" | "first-letter" => return None,
                        _ => return None,
                    };
                    compound.pseudos.push(pseudo);
                    any = true;
                }
                ch if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '\\' || !ch.is_ascii() => {
                    let first = self.parse_ident()?;
                    let tag = if self.peek() == Some('|') {
                        self.bump();
                        self.parse_ident()?
                    } else {
                        first
                    };
                    compound.tag = Some(tag.to_ascii_lowercase());
                    any = true;
                }
                ']' => return None,
                _ => break,
            }
            if let Some(next) = self.peek()
                && !matches!(next, '*' | '#' | '.' | '[' | ':' | '|')
                && !(next.is_ascii_alphanumeric() || next == '_' || next == '-' || next == '\\' || !next.is_ascii())
            {
                break;
            }
        }
        if any { Some(compound) } else { None }
    }

    fn read_paren_arg(&mut self) -> Option<String> {
        if self.peek() != Some('(') {
            return None;
        }
        self.bump();
        let start = self.pos;
        let mut depth = 1i32;
        let mut quote: Option<char> = None;
        let mut escape = false;
        while let Some(ch) = self.peek() {
            if let Some(q) = quote {
                self.bump();
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    self.bump();
                }
                '(' => {
                    depth += 1;
                    self.bump();
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        let arg = self.s.get(start..self.pos)?.trim().to_string();
                        self.bump();
                        return Some(arg);
                    }
                    self.bump();
                }
                _ => {
                    self.bump();
                }
            }
        }
        None
    }

    fn parse_attr(&mut self) -> Option<AttrSelector> {
        if self.peek() != Some('[') {
            return None;
        }
        self.bump();
        self.skip_ws();
        let mut name = String::new();
        while let Some(ch) = self.peek() {
            if ch == '\\' {
                self.bump();
                name.push(self.read_escape()?);
                continue;
            }
            if ch == '|' {
                let bytes = self.s.as_bytes();
                if bytes.get(self.pos + 1) == Some(&b'=') {
                    break;
                }
                self.bump();
                name.push(':');
                continue;
            }
            if ch.is_whitespace() || matches!(ch, ']' | '=' | '~' | '^' | '$' | '*') {
                break;
            }
            self.bump();
            name.push(ch);
        }
        if name.is_empty() {
            return None;
        }
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Some(AttrSelector {
                name,
                op: AttrOp::Exists,
                value: String::new(),
                case_insensitive: false,
            });
        }
        let op = match self.bump()? {
            '=' => AttrOp::Equals,
            '~' => {
                if self.bump() != Some('=') {
                    return None;
                }
                AttrOp::Includes
            }
            '|' => {
                if self.bump() != Some('=') {
                    return None;
                }
                AttrOp::DashMatch
            }
            '^' => {
                if self.bump() != Some('=') {
                    return None;
                }
                AttrOp::Prefix
            }
            '$' => {
                if self.bump() != Some('=') {
                    return None;
                }
                AttrOp::Suffix
            }
            '*' => {
                if self.bump() != Some('=') {
                    return None;
                }
                AttrOp::Substring
            }
            _ => return None,
        };
        self.skip_ws();
        let value = match self.peek()? {
            '"' | '\'' => {
                let q = self.bump()?;
                let mut out = String::new();
                loop {
                    let ch = self.bump()?;
                    if ch == q {
                        break;
                    }
                    if ch == '\\' {
                        out.push(self.read_escape()?);
                    } else {
                        out.push(ch);
                    }
                }
                out
            }
            _ => {
                let mut out = String::new();
                while let Some(ch) = self.peek() {
                    if ch.is_whitespace() || ch == ']' {
                        break;
                    }
                    if ch == '\\' {
                        self.bump();
                        out.push(self.read_escape()?);
                    } else {
                        self.bump();
                        out.push(ch);
                    }
                }
                if out.is_empty() {
                    return None;
                }
                out
            }
        };
        self.skip_ws();
        let mut case_insensitive = false;
        if let Some(flag) = self.peek()
            && (flag == 'i' || flag == 'I' || flag == 's' || flag == 'S')
        {
            let after = self.s.get(self.pos + flag.len_utf8()..).and_then(|rest| rest.chars().next());
            if after.is_some_and(|c| c.is_whitespace() || c == ']') {
                self.bump();
                case_insensitive = flag == 'i' || flag == 'I';
                self.skip_ws();
            }
        }
        if self.peek() != Some(']') {
            return None;
        }
        self.bump();
        Some(AttrSelector {
            name,
            op,
            value,
            case_insensitive,
        })
    }
}

fn parse_nth(arg: &str) -> Option<(i32, i32)> {
    let compact: String = arg.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    if lower == "odd" {
        return Some((2, 1));
    }
    if lower == "even" {
        return Some((2, 0));
    }
    if let Some(pos) = lower.find('n') {
        let a_part = lower.get(..pos)?;
        let b_part = lower.get(pos + 1..)?;
        let a = if a_part.is_empty() || a_part == "+" {
            1
        } else if a_part == "-" {
            -1
        } else {
            a_part.parse::<i32>().ok()?
        };
        let b = if b_part.is_empty() {
            0
        } else {
            b_part.parse::<i32>().ok()?
        };
        Some((a, b))
    } else {
        let b = lower.parse::<i32>().ok()?;
        Some((0, b))
    }
}

fn selector_specificity(selector: &Selector) -> (u16, u16, u16) {
    let mut ids = 0u16;
    let mut classes = 0u16;
    let mut tags = 0u16;
    for part in &selector.parts {
        if part.id.is_some() {
            ids = ids.saturating_add(1);
        }
        classes = classes.saturating_add(part.class_count);
        classes = classes.saturating_add(part.attrs.len() as u16);
        if part.tag.is_some() {
            tags = tags.saturating_add(1);
        }
        for pseudo in &part.pseudos {
            match pseudo {
                Pseudo::Not(inner) => {
                    let (a, b, c) = compound_specificity(inner);
                    ids = ids.saturating_add(a);
                    classes = classes.saturating_add(b);
                    tags = tags.saturating_add(c);
                }
                _ => classes = classes.saturating_add(1),
            }
        }
    }
    (ids, classes, tags)
}

fn compound_specificity(part: &CompoundSelector) -> (u16, u16, u16) {
    let mut ids = 0u16;
    let mut classes = 0u16;
    let mut tags = 0u16;
    if part.id.is_some() {
        ids = ids.saturating_add(1);
    }
    classes = classes.saturating_add(part.class_count);
    classes = classes.saturating_add(part.attrs.len() as u16);
    if part.tag.is_some() {
        tags = tags.saturating_add(1);
    }
    for pseudo in &part.pseudos {
        match pseudo {
            Pseudo::Not(inner) => {
                let (a, b, c) = compound_specificity(inner);
                ids = ids.saturating_add(a);
                classes = classes.saturating_add(b);
                tags = tags.saturating_add(c);
            }
            _ => classes = classes.saturating_add(1),
        }
    }
    (ids, classes, tags)
}

fn parse_selector_text(input: &str, max_depth: usize) -> Option<Selector> {
    if max_depth == 0 {
        return None;
    }
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let mut parser = SelParser { s: text, pos: 0 };
    let mut parts = vec![parser.parse_compound()?];
    let mut combinators = Vec::new();
    loop {
        let had_ws = parser.skip_ws();
        if parser.eof() {
            break;
        }
        let comb = match parser.peek()? {
            '>' => {
                parser.bump();
                Combinator::Child
            }
            '+' => {
                parser.bump();
                Combinator::Adjacent
            }
            '~' => {
                parser.bump();
                Combinator::General
            }
            _ if had_ws => Combinator::Descendant,
            _ => return None,
        };
        parser.skip_ws();
        if parser.eof() {
            return None;
        }
        let compound = parser.parse_compound()?;
        parts.push(compound);
        combinators.push(comb);
        if parts.len() > max_depth {
            return None;
        }
    }
    if parts.len() > max_depth {
        return None;
    }
    Some(Selector { parts, combinators })
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.chars().peekable();
    let mut quote: Option<char> = None;
    let mut escape = false;
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = '\0';
            for c in chars.by_ref() {
                if prev == '*' && c == '/' {
                    break;
                }
                prev = c;
            }
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    out
}

fn split_top_level(s: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            c if c == delim && depth <= 0 => {
                if let Some(part) = s.get(start..i) {
                    out.push(part);
                }
                start = i + ch.len_utf8();
            }
            _ => {}
        }
    }
    if let Some(part) = s.get(start..) {
        out.push(part);
    }
    out
}

fn split_ws_top(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            if start.is_none() {
                start = Some(i);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                if start.is_none() {
                    start = Some(i);
                }
            }
            '(' | '[' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            ')' | ']' => {
                depth -= 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            c if c.is_whitespace() && depth <= 0 => {
                if let Some(st) = start.take()
                    && let Some(token) = s.get(st..i)
                {
                    out.push(token);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start
        && let Some(token) = s.get(st..)
    {
        out.push(token);
    }
    out
}

fn four<'a>(tokens: &[&'a str]) -> Option<[&'a str; 4]> {
    match tokens {
        [a] => Some([a, a, a, a]),
        [a, b] => Some([a, b, a, b]),
        [a, b, c] => Some([a, b, c, b]),
        [a, b, c, d] => Some([a, b, c, d]),
        _ => None,
    }
}

fn find_top(s: &str, start: usize, end: usize, stops: &[char]) -> Option<(usize, char)> {
    let slice = s.get(start..end)?;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (off, ch) in slice.char_indices() {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' if paren > 0 => paren -= 1,
            '[' => bracket += 1,
            ']' if bracket > 0 => bracket -= 1,
            _ => {}
        }
        if paren == 0 && bracket == 0 && stops.contains(&ch) {
            return Some((start + off, ch));
        }
    }
    None
}

fn find_matching_brace(s: &str, start: usize, end: usize) -> (usize, usize) {
    let Some(slice) = s.get(start..end) else {
        return (end, end);
    };
    let mut depth = 1i32;
    let mut paren = 0i32;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (off, ch) in slice.char_indices() {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => paren += 1,
            ')' => {
                if paren > 0 {
                    paren -= 1;
                }
            }
            '{' if paren == 0 => depth += 1,
            '}' if paren == 0 => {
                depth -= 1;
                if depth == 0 {
                    let pos = start + off;
                    return (pos, pos + 1);
                }
            }
            _ => {}
        }
    }
    (end, end)
}

const MAX_IMPORTED_STYLESHEETS: usize = 64;

struct SheetParser<'a> {
    css: &'a str,
    pos: usize,
    limits: &'a Limits,
    base_path: &'a str,
    order: &'a mut u32,
    sheet: Stylesheet,
    imports_seen: FxHashSet<String>,
}

impl<'a> SheetParser<'a> {
    fn skip_ws(&mut self, end: usize) {
        while self.pos < end {
            let Some(ch) = self.css.get(self.pos..).and_then(|rest| rest.chars().next()) else {
                break;
            };
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse_range(&mut self, end: usize, allow_imports: bool, depth: usize) {
        while self.pos < end {
            self.skip_ws(end);
            if self.pos >= end {
                break;
            }
            let Some(&byte) = self.css.as_bytes().get(self.pos) else {
                break;
            };
            if byte == b'}' {
                self.pos += 1;
                continue;
            }
            if byte == b'@' {
                self.parse_at_rule(end, allow_imports, depth);
            } else {
                self.parse_style_rule(end);
            }
        }
    }

    fn parse_style_rule(&mut self, end: usize) {
        let Some((brace_pos, stop)) = find_top(self.css, self.pos, end, &['{', '}']) else {
            self.pos = end;
            return;
        };
        if stop == '}' {
            self.pos = brace_pos + 1;
            return;
        }
        let selector_text = self.css.get(self.pos..brace_pos).unwrap_or("").trim();
        let (body_end, next_pos) = find_matching_brace(self.css, brace_pos + 1, end);
        self.pos = next_pos;
        if self.sheet.rules.len() >= self.limits.max_style_rules {
            return;
        }
        let body = self.css.get(brace_pos + 1..body_end).unwrap_or("");
        let decls: Arc<[Declaration]> = parse_declarations(body).into();
        if decls.is_empty() {
            return;
        }
        let base_path: Arc<str> = Arc::from(self.base_path);
        for selector_part in split_top_level(selector_text, ',') {
            if self.sheet.rules.len() >= self.limits.max_style_rules {
                break;
            }
            let Some(selector) = parse_selector_text(selector_part, self.limits.max_selector_depth) else {
                continue;
            };
            let specificity = selector_specificity(&selector);
            let order = *self.order;
            *self.order = (*self.order).saturating_add(1);
            self.sheet.rules.push(StyleRule {
                selector,
                specificity,
                order,
                decls: Arc::clone(&decls),
                base_path: Arc::clone(&base_path),
            });
        }
    }

    fn parse_at_rule(&mut self, end: usize, allow_imports: bool, depth: usize) {
        if self.css.as_bytes().get(self.pos) == Some(&b'@') {
            self.pos += 1;
        }
        let name_start = self.pos;
        while let Some(&byte) = self.css.as_bytes().get(self.pos) {
            if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let name = self.css.get(name_start..self.pos).unwrap_or("");
        self.skip_ws(end);
        if name.eq_ignore_ascii_case("import") {
            let Some((stop_pos, stop)) = find_top(self.css, self.pos, end, &[';', '{', '}']) else {
                self.pos = end;
                return;
            };
            let prelude = self.css.get(self.pos..stop_pos).unwrap_or("");
            match stop {
                ';' => self.pos = stop_pos + 1,
                '{' => {
                    let (_, next_pos) = find_matching_brace(self.css, stop_pos + 1, end);
                    self.pos = next_pos;
                    return;
                }
                _ => {
                    self.pos = stop_pos;
                    return;
                }
            }
            if allow_imports
                && depth == 0
                && self.sheet.imports.len() < MAX_IMPORTED_STYLESHEETS
                && let Some((url, media)) = parse_import_prelude(prelude)
                && media_matches(&media)
                && let Some(resolved) = resolve_asset_url(&url, self.base_path)
                && self.imports_seen.insert(resolved.clone())
            {
                self.sheet.imports.push(resolved);
            }
            return;
        }
        if name.eq_ignore_ascii_case("font-face") {
            let Some((stop_pos, stop)) = find_top(self.css, self.pos, end, &['{', ';', '}']) else {
                self.pos = end;
                return;
            };
            match stop {
                '{' => {
                    let (body_end, next_pos) = find_matching_brace(self.css, stop_pos + 1, end);
                    self.pos = next_pos;
                    if self.sheet.font_faces.len() < self.limits.max_style_rules {
                        let body = self.css.get(stop_pos + 1..body_end).unwrap_or("");
                        if let Some(face) = parse_font_face(body, self.base_path) {
                            self.sheet.font_faces.push(face);
                        }
                    }
                }
                ';' => self.pos = stop_pos + 1,
                _ => self.pos = stop_pos,
            }
            return;
        }
        if name.eq_ignore_ascii_case("media") {
            let Some((stop_pos, stop)) = find_top(self.css, self.pos, end, &['{', ';', '}']) else {
                self.pos = end;
                return;
            };
            match stop {
                '{' => {
                    let query = self.css.get(self.pos..stop_pos).unwrap_or("");
                    let (body_end, next_pos) = find_matching_brace(self.css, stop_pos + 1, end);
                    if media_matches(query) && depth < 4 {
                        self.pos = stop_pos + 1;
                        self.parse_range(body_end, false, depth + 1);
                    }
                    self.pos = next_pos;
                }
                ';' => self.pos = stop_pos + 1,
                _ => self.pos = stop_pos,
            }
            return;
        }
        let Some((stop_pos, stop)) = find_top(self.css, self.pos, end, &[';', '{', '}']) else {
            self.pos = end;
            return;
        };
        match stop {
            ';' => self.pos = stop_pos + 1,
            '{' => {
                let (_, next_pos) = find_matching_brace(self.css, stop_pos + 1, end);
                self.pos = next_pos;
            }
            _ => self.pos = stop_pos,
        }
    }
}

fn parse_import_prelude(prelude: &str) -> Option<(String, String)> {
    let text = prelude.trim();
    let bytes = text.as_bytes();
    if bytes.len() >= 4
        && bytes.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"url("))
    {
        let mut depth = 1i32;
        let mut i = 4usize;
        while i < text.len() {
            let ch = text.get(i..).and_then(|rest| rest.chars().next())?;
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    let inner = text.get(4..i).unwrap_or("").trim();
                    let media = text.get(i + 1..).unwrap_or("").trim().to_string();
                    return Some((unquote(inner), media));
                }
            }
            i += ch.len_utf8();
        }
        None
    } else {
        let (value, used) = read_quoted_prefix(text)?;
        let media = text.get(used..).unwrap_or("").trim().to_string();
        Some((value, media))
    }
}

fn read_quoted_prefix(s: &str) -> Option<(String, usize)> {
    let q = s.get(..1).and_then(|head| head.chars().next())?;
    if q != '"' && q != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut pos = q.len_utf8();
    while pos < s.len() {
        let ch = s.get(pos..).and_then(|rest| rest.chars().next())?;
        pos += ch.len_utf8();
        if ch == q {
            return Some((out, pos));
        }
        if ch == '\\' {
            let esc = s.get(pos..).and_then(|rest| rest.chars().next())?;
            out.push(esc);
            pos += esc.len_utf8();
        } else {
            out.push(ch);
        }
    }
    None
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 {
        let bytes = t.as_bytes();
        if let (Some(&first), Some(&last)) = (bytes.first(), bytes.last())
            && first == last
            && (first == b'"' || first == b'\'')
        {
            return t.get(1..t.len() - 1).unwrap_or(t).to_string();
        }
    }
    t.to_string()
}

fn media_matches(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    for part in split_top_level(trimmed, ',') {
        if media_query_matches(part.trim()) {
            return true;
        }
    }
    false
}

fn media_query_matches(query: &str) -> bool {
    let lower = query.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.contains("prefers-color-scheme") {
        if lower.contains("dark") {
            return false;
        }
        if !lower.contains("light") {
            return false;
        }
    }
    if let Some(rest) = lower.strip_prefix("not ") {
        return !media_query_matches(rest);
    }
    let rest = lower.strip_prefix("only ").unwrap_or(lower.as_str());
    let rest = rest.trim();
    if rest.starts_with('(') {
        return true;
    }
    let media_type = rest
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .trim();
    matches!(media_type, "" | "all" | "screen")
}

fn parse_font_face(body: &str, base_path: &str) -> Option<FontFaceRule> {
    let decls = parse_declarations(body);
    let mut family = String::new();
    let mut src = String::new();
    let mut weight = 400u16;
    let mut italic = false;
    for decl in &decls {
        match decl.name.as_str() {
            "font-family" => {
                let first = split_top_level(&decl.value, ',').first().copied().unwrap_or("");
                family = unquote(first);
            }
            "src" => {
                for raw in find_urls(&decl.value) {
                    if let Some(resolved) = resolve_asset_url(&raw, base_path) {
                        src = resolved;
                        break;
                    }
                }
            }
            "font-weight" => {
                weight = parse_font_weight(&decl.value, 400);
            }
            "font-style" => {
                let v = decl.value.trim();
                italic = v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("oblique");
            }
            _ => {}
        }
    }
    if family.is_empty() || src.is_empty() {
        return None;
    }
    Some(FontFaceRule {
        family,
        src,
        weight,
        italic,
    })
}

fn parse_font_weight(value: &str, current: u16) -> u16 {
    let first = value.split_whitespace().next().unwrap_or("");
    let lower = first.to_ascii_lowercase();
    if lower == "normal" {
        return 400;
    }
    if lower == "bold" {
        return 700;
    }
    if lower == "bolder" {
        return if current >= 600 { 900 } else { 700 };
    }
    if lower == "lighter" {
        return if current <= 500 { 100 } else { 400 };
    }
    match lower.parse::<f32>() {
        Ok(n) if n.is_finite() => n.round().clamp(100.0, 900.0) as u16,
        _ => current,
    }
}

fn parse_declarations_impl(input: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for segment in split_top_level(input, ';') {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            continue;
        };
        let name = trimmed.get(..colon).unwrap_or("").trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let raw_value = trimmed.get(colon + 1..).unwrap_or("").trim();
        if raw_value.is_empty() {
            continue;
        }
        let (value, important) = strip_important(raw_value);
        if value.is_empty() {
            continue;
        }
        out.push(Declaration {
            name,
            value: value.to_string(),
            important,
        });
    }
    out
}

/// Parse a declaration list into individual declarations.
pub fn parse_declarations(s: &str) -> Vec<Declaration> {
    if s.contains("/*") {
        let cleaned = strip_comments(s);
        parse_declarations_impl(&cleaned)
    } else {
        parse_declarations_impl(s)
    }
}

fn strip_important(value: &str) -> (&str, bool) {
    let trimmed = value.trim_end();
    if let Some(tail) = trimmed.get(trimmed.len().saturating_sub(9)..)
        && tail.eq_ignore_ascii_case("important")
    {
        let before = trimmed.get(..trimmed.len().saturating_sub(9)).unwrap_or("").trim_end();
        if let Some(without_bang) = before.strip_suffix('!') {
            return (without_bang.trim_end(), true);
        }
    }
    (value.trim(), false)
}

fn is_external_url(url: &str) -> bool {
    if url.starts_with("//") {
        return true;
    }
    let bytes = url.as_bytes();
    if let Some(&first) = bytes.first()
        && first.is_ascii_alphabetic()
    {
        for &byte in bytes.iter().skip(1) {
            if byte == b':' {
                return true;
            }
            if !(byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'-' || byte == b'.') {
                return false;
            }
        }
    }
    false
}

fn resolve_asset_url(raw: &str, base_path: &str) -> Option<String> {
    let url = raw.trim();
    if url.is_empty() || url.starts_with('#') {
        return None;
    }
    if url.as_bytes().get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:")) {
        return Some(url.to_string());
    }
    if is_external_url(url) {
        return None;
    }
    resolve_href(base_path, url).into_href()
}

fn find_urls(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < s.len() {
        let is_url = bytes.get(i..i + 4).is_some_and(|p| p.eq_ignore_ascii_case(b"url("));
        let prev_ok = i == 0
            || !bytes
                .get(i - 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_');
        if is_url && prev_ok {
            let mut j = i + 4;
            let mut value = String::new();
            let mut quote: Option<char> = None;
            let mut closed = false;
            while j < s.len() {
                let Some(ch) = s.get(j..).and_then(|rest| rest.chars().next()) else {
                    break;
                };
                if let Some(q) = quote {
                    if ch == q {
                        quote = None;
                        j += ch.len_utf8();
                    } else if ch == '\\' {
                        j += ch.len_utf8();
                        if let Some(esc) = s.get(j..).and_then(|rest| rest.chars().next()) {
                            value.push(esc);
                            j += esc.len_utf8();
                        }
                    } else {
                        value.push(ch);
                        j += ch.len_utf8();
                    }
                } else if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    j += ch.len_utf8();
                } else if ch == ')' {
                    closed = true;
                    j += ch.len_utf8();
                    break;
                } else {
                    value.push(ch);
                    j += ch.len_utf8();
                }
            }
            if closed {
                out.push(value.trim().to_string());
                i = j;
                continue;
            }
            break;
        }
        let Some(ch) = s.get(i..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        i += ch.len_utf8();
    }
    out
}

#[derive(Clone, Copy)]
enum LenVal {
    Pt(f32),
    Percent(f32),
}

fn parse_len_value(s: &str, em: f32, root: f32, viewport: Option<(f32, f32)>) -> Option<LenVal> {
    let text = s.trim();
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut digits = false;
    while let Some(&byte) = bytes.get(i) {
        if byte.is_ascii_digit() {
            digits = true;
            i += 1;
        } else if byte == b'.' {
            i += 1;
        } else {
            break;
        }
    }
    if !digits {
        return None;
    }
    let num = text.get(..i)?.parse::<f32>().ok()?;
    if !num.is_finite() {
        return None;
    }
    let unit = text.get(i..)?.trim();
    if unit.is_empty() {
        return Some(LenVal::Pt(num * 0.75));
    }
    if unit == "%" {
        return Some(LenVal::Percent(num));
    }
    let pt = if unit.eq_ignore_ascii_case("pt") {
        num
    } else if unit.eq_ignore_ascii_case("px") {
        num * 0.75
    } else if unit.eq_ignore_ascii_case("pc") {
        num * 12.0
    } else if unit.eq_ignore_ascii_case("in") {
        num * 72.0
    } else if unit.eq_ignore_ascii_case("cm") {
        num * (72.0 / 2.54)
    } else if unit.eq_ignore_ascii_case("mm") {
        num * (72.0 / 25.4)
    } else if unit.eq_ignore_ascii_case("q") {
        num * (72.0 / 101.6)
    } else if unit.eq_ignore_ascii_case("em") {
        num * em
    } else if unit.eq_ignore_ascii_case("rem") {
        num * root
    } else if unit.eq_ignore_ascii_case("ex") || unit.eq_ignore_ascii_case("ch") {
        num * em * 0.5
    } else if unit.eq_ignore_ascii_case("vw") {
        let width = viewport.map(|v| v.0).unwrap_or(420.0);
        num * width / 100.0
    } else if unit.eq_ignore_ascii_case("vh") {
        let height = viewport.map(|v| v.1).unwrap_or(595.0);
        num * height / 100.0
    } else if unit.eq_ignore_ascii_case("vmin") {
        let (width, height) = viewport.unwrap_or((420.0, 595.0));
        num * width.min(height) / 100.0
    } else if unit.eq_ignore_ascii_case("vmax") {
        let (width, height) = viewport.unwrap_or((420.0, 595.0));
        num * width.max(height) / 100.0
    } else {
        return None;
    };
    if pt.is_finite() {
        Some(LenVal::Pt(pt))
    } else {
        None
    }
}

fn parse_pt(s: &str, em: f32, root: f32, viewport: Option<(f32, f32)>, percent_basis: f32) -> Option<f32> {
    match parse_len_value(s, em, root, viewport)? {
        LenVal::Pt(v) => Some(v),
        LenVal::Percent(p) => {
            let v = percent_basis * p / 100.0;
            if v.is_finite() { Some(v) } else { None }
        }
    }
}

fn parse_number(s: &str) -> Option<f32> {
    let v = s.trim().parse::<f32>().ok()?;
    if v.is_finite() { Some(v) } else { None }
}

fn parse_font_size(value: &str, parent_fs: f32, viewport: Option<(f32, f32)>) -> Option<f32> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "smaller" {
        return Some((parent_fs * (5.0 / 6.0)).clamp(4.0, 96.0));
    }
    if lower == "larger" {
        return Some((parent_fs * 1.2).clamp(4.0, 96.0));
    }
    let keyword = match lower.as_str() {
        "xx-small" => Some(0.6),
        "x-small" => Some(0.75),
        "small" => Some(0.9),
        "medium" => Some(1.0),
        "large" => Some(1.2),
        "x-large" => Some(1.5),
        "xx-large" => Some(2.0),
        "xxx-large" => Some(3.0),
        _ => None,
    };
    if let Some(scale) = keyword {
        return Some((NOMINAL_ROOT_PT * scale).clamp(4.0, 96.0));
    }
    let pt = parse_pt(trimmed, parent_fs, NOMINAL_ROOT_PT, viewport, parent_fs)?;
    Some(pt.clamp(4.0, 96.0))
}

fn parse_hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let bytes = hex.as_bytes();
    let pair = |a: u8, b: u8| -> Option<u8> { Some(parse_hex_digit(a)? * 16 + parse_hex_digit(b)?) };
    match bytes.len() {
        3 | 4 => {
            let r = parse_hex_digit(*bytes.first()?)? * 17;
            let g = parse_hex_digit(*bytes.get(1)?)? * 17;
            let b = parse_hex_digit(*bytes.get(2)?)? * 17;
            let a = match bytes.get(3) {
                Some(&byte) => parse_hex_digit(byte)? * 17,
                None => 255,
            };
            Some(Color::rgba(r, g, b, a))
        }
        6 | 8 => {
            let r = pair(*bytes.first()?, *bytes.get(1)?)?;
            let g = pair(*bytes.get(2)?, *bytes.get(3)?)?;
            let b = pair(*bytes.get(4)?, *bytes.get(5)?)?;
            let a = match (bytes.get(6), bytes.get(7)) {
                (Some(&x), Some(&y)) => pair(x, y)?,
                _ => 255,
            };
            Some(Color::rgba(r, g, b, a))
        }
        _ => None,
    }
}

fn split_function_call(text: &str) -> Option<(&str, &str)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close + 1 != text.len() {
        return None;
    }
    let name = text.get(..open)?.trim();
    let args = text.get(open + 1..close)?;
    Some((name, args))
}

fn parse_rgb_channel(token: &str) -> Option<u8> {
    let t = token.trim();
    let (value, percent) = match t.strip_suffix('%') {
        Some(v) => (v.trim().parse::<f32>().ok()?, true),
        None => (t.parse::<f32>().ok()?, false),
    };
    if !value.is_finite() {
        return None;
    }
    let scaled = if percent { value / 100.0 * 255.0 } else { value };
    Some(scaled.round().clamp(0.0, 255.0) as u8)
}

fn parse_alpha_channel(token: &str) -> Option<u8> {
    let t = token.trim();
    let (value, percent) = match t.strip_suffix('%') {
        Some(v) => (v.trim().parse::<f32>().ok()?, true),
        None => (t.parse::<f32>().ok()?, false),
    };
    if !value.is_finite() {
        return None;
    }
    let alpha = if percent { value / 100.0 } else { value };
    Some((alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_rgb_color(args: &str) -> Option<Color> {
    let (channels, alpha_token): (Vec<&str>, Option<&str>) = if args.contains(',') {
        let parts = split_top_level(args, ',');
        if parts.len() == 3 {
            (parts, None)
        } else if parts.len() == 4 {
            (parts.get(..3)?.to_vec(), parts.get(3).copied())
        } else {
            return None;
        }
    } else {
        let slash_parts = split_top_level(args, '/');
        let color_part = slash_parts.first().copied()?;
        let alpha_part = match slash_parts.len() {
            1 => None,
            2 => slash_parts.get(1).copied(),
            _ => return None,
        };
        let tokens = split_ws_top(color_part);
        if let Some(alpha) = alpha_part {
            if tokens.len() != 3 {
                return None;
            }
            (tokens, Some(alpha))
        } else if tokens.len() == 3 {
            (tokens, None)
        } else if tokens.len() == 4 {
            (tokens.get(..3)?.to_vec(), tokens.get(3).copied())
        } else {
            return None;
        }
    };
    let r = parse_rgb_channel(channels.first()?)?;
    let g = parse_rgb_channel(channels.get(1)?)?;
    let b = parse_rgb_channel(channels.get(2)?)?;
    let a = match alpha_token {
        Some(tok) => parse_alpha_channel(tok)?,
        None => 255,
    };
    Some(Color::rgba(r, g, b, a))
}

fn parse_hue(token: &str) -> Option<f32> {
    let lower = token.trim().to_ascii_lowercase();
    let (num_text, scale) = if let Some(v) = lower.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("turn") {
        (v, 360.0)
    } else if let Some(v) = lower.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = lower.strip_suffix("rad") {
        (v, 180.0 / std::f32::consts::PI)
    } else {
        (lower.as_str(), 1.0)
    };
    let value = num_text.trim().parse::<f32>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(value * scale)
}

fn parse_percent_01(token: &str) -> Option<f32> {
    let t = token.trim();
    let stripped = t.strip_suffix('%').unwrap_or(t);
    let value = stripped.trim().parse::<f32>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some((value / 100.0).clamp(0.0, 1.0))
}

fn parse_hsl_color(args: &str) -> Option<Color> {
    let (channels, alpha_token): (Vec<&str>, Option<&str>) = if args.contains(',') {
        let parts = split_top_level(args, ',');
        if parts.len() == 3 {
            (parts, None)
        } else if parts.len() == 4 {
            (parts.get(..3)?.to_vec(), parts.get(3).copied())
        } else {
            return None;
        }
    } else {
        let slash_parts = split_top_level(args, '/');
        let color_part = slash_parts.first().copied()?;
        let alpha_part = match slash_parts.len() {
            1 => None,
            2 => slash_parts.get(1).copied(),
            _ => return None,
        };
        let tokens = split_ws_top(color_part);
        if let Some(alpha) = alpha_part {
            if tokens.len() != 3 {
                return None;
            }
            (tokens, Some(alpha))
        } else if tokens.len() == 3 {
            (tokens, None)
        } else if tokens.len() == 4 {
            (tokens.get(..3)?.to_vec(), tokens.get(3).copied())
        } else {
            return None;
        }
    };
    let hue = parse_hue(channels.first()?)?;
    let sat = parse_percent_01(channels.get(1)?)?;
    let light = parse_percent_01(channels.get(2)?)?;
    let a = match alpha_token {
        Some(tok) => parse_alpha_channel(tok)?,
        None => 255,
    };
    let h = hue.rem_euclid(360.0);
    let c = (1.0 - (2.0 * light - 1.0).abs()) * sat;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = light - c / 2.0;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Some(Color::rgba(
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        a,
    ))
}

/// Parse a CSS color (hex, rgb/rgba, hsl/hsla, transparent, and all named colors).
pub fn parse_color(s: &str) -> Option<Color> {
    let text = s.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some((name, args)) = split_function_call(text) {
        if name.eq_ignore_ascii_case("rgb") || name.eq_ignore_ascii_case("rgba") {
            return parse_rgb_color(args);
        }
        if name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla") {
            return parse_hsl_color(args);
        }
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let (r, g, b) = match lower.as_str() {
        "transparent" => return Some(Color::TRANSPARENT),
        "aliceblue" => (240, 248, 255),
        "antiquewhite" => (250, 235, 215),
        "aqua" => (0, 255, 255),
        "aquamarine" => (127, 255, 212),
        "azure" => (240, 255, 255),
        "beige" => (245, 245, 220),
        "bisque" => (255, 228, 196),
        "black" => (0, 0, 0),
        "blanchedalmond" => (255, 235, 205),
        "blue" => (0, 0, 255),
        "blueviolet" => (138, 43, 226),
        "brown" => (165, 42, 42),
        "burlywood" => (222, 184, 135),
        "cadetblue" => (95, 158, 160),
        "chartreuse" => (127, 255, 0),
        "chocolate" => (210, 105, 30),
        "coral" => (255, 127, 80),
        "cornflowerblue" => (100, 149, 237),
        "cornsilk" => (255, 248, 220),
        "crimson" => (220, 20, 60),
        "cyan" => (0, 255, 255),
        "darkblue" => (0, 0, 139),
        "darkcyan" => (0, 139, 139),
        "darkgoldenrod" => (184, 134, 11),
        "darkgray" => (169, 169, 169),
        "darkgreen" => (0, 100, 0),
        "darkgrey" => (169, 169, 169),
        "darkkhaki" => (189, 183, 107),
        "darkmagenta" => (139, 0, 139),
        "darkolivegreen" => (85, 107, 47),
        "darkorange" => (255, 140, 0),
        "darkorchid" => (153, 50, 204),
        "darkred" => (139, 0, 0),
        "darksalmon" => (233, 150, 122),
        "darkseagreen" => (143, 188, 143),
        "darkslateblue" => (72, 61, 139),
        "darkslategray" => (47, 79, 79),
        "darkslategrey" => (47, 79, 79),
        "darkturquoise" => (0, 206, 209),
        "darkviolet" => (148, 0, 211),
        "deeppink" => (255, 20, 147),
        "deepskyblue" => (0, 191, 255),
        "dimgray" => (105, 105, 105),
        "dimgrey" => (105, 105, 105),
        "dodgerblue" => (30, 144, 255),
        "firebrick" => (178, 34, 34),
        "floralwhite" => (255, 250, 240),
        "forestgreen" => (34, 139, 34),
        "fuchsia" => (255, 0, 255),
        "gainsboro" => (220, 220, 220),
        "ghostwhite" => (248, 248, 255),
        "gold" => (255, 215, 0),
        "goldenrod" => (218, 165, 32),
        "gray" => (128, 128, 128),
        "green" => (0, 128, 0),
        "greenyellow" => (173, 255, 47),
        "grey" => (128, 128, 128),
        "honeydew" => (240, 255, 240),
        "hotpink" => (255, 105, 180),
        "indianred" => (205, 92, 92),
        "indigo" => (75, 0, 130),
        "ivory" => (255, 255, 240),
        "khaki" => (240, 230, 140),
        "lavender" => (230, 230, 250),
        "lavenderblush" => (255, 240, 245),
        "lawngreen" => (124, 252, 0),
        "lemonchiffon" => (255, 250, 205),
        "lightblue" => (173, 216, 230),
        "lightcoral" => (240, 128, 128),
        "lightcyan" => (224, 255, 255),
        "lightgoldenrodyellow" => (250, 250, 210),
        "lightgray" => (211, 211, 211),
        "lightgreen" => (144, 238, 144),
        "lightgrey" => (211, 211, 211),
        "lightpink" => (255, 182, 193),
        "lightsalmon" => (255, 160, 122),
        "lightseagreen" => (32, 178, 170),
        "lightskyblue" => (135, 206, 250),
        "lightslategray" => (119, 136, 153),
        "lightslategrey" => (119, 136, 153),
        "lightsteelblue" => (176, 196, 222),
        "lightyellow" => (255, 255, 224),
        "lime" => (0, 255, 0),
        "limegreen" => (50, 205, 50),
        "linen" => (250, 240, 230),
        "magenta" => (255, 0, 255),
        "maroon" => (128, 0, 0),
        "mediumaquamarine" => (102, 205, 170),
        "mediumblue" => (0, 0, 205),
        "mediumorchid" => (186, 85, 211),
        "mediumpurple" => (147, 112, 219),
        "mediumseagreen" => (60, 179, 113),
        "mediumslateblue" => (123, 104, 238),
        "mediumspringgreen" => (0, 250, 154),
        "mediumturquoise" => (72, 209, 204),
        "mediumvioletred" => (199, 21, 133),
        "midnightblue" => (25, 25, 112),
        "mintcream" => (245, 255, 250),
        "mistyrose" => (255, 228, 225),
        "moccasin" => (255, 228, 181),
        "navajowhite" => (255, 222, 173),
        "navy" => (0, 0, 128),
        "oldlace" => (253, 245, 230),
        "olive" => (128, 128, 0),
        "olivedrab" => (107, 142, 35),
        "orange" => (255, 165, 0),
        "orangered" => (255, 69, 0),
        "orchid" => (218, 112, 214),
        "palegoldenrod" => (238, 232, 170),
        "palegreen" => (152, 251, 152),
        "paleturquoise" => (175, 238, 238),
        "palevioletred" => (219, 112, 147),
        "papayawhip" => (255, 239, 213),
        "peachpuff" => (255, 218, 185),
        "peru" => (205, 133, 63),
        "pink" => (255, 192, 203),
        "plum" => (221, 160, 221),
        "powderblue" => (176, 224, 230),
        "purple" => (128, 0, 128),
        "rebeccapurple" => (102, 51, 153),
        "red" => (255, 0, 0),
        "rosybrown" => (188, 143, 143),
        "royalblue" => (65, 105, 225),
        "saddlebrown" => (139, 69, 19),
        "salmon" => (250, 128, 114),
        "sandybrown" => (244, 164, 96),
        "seagreen" => (46, 139, 87),
        "seashell" => (255, 245, 238),
        "sienna" => (160, 82, 45),
        "silver" => (192, 192, 192),
        "skyblue" => (135, 206, 235),
        "slateblue" => (106, 90, 205),
        "slategray" => (112, 128, 144),
        "slategrey" => (112, 128, 144),
        "snow" => (255, 250, 250),
        "springgreen" => (0, 255, 127),
        "steelblue" => (70, 130, 180),
        "tan" => (210, 180, 140),
        "teal" => (0, 128, 128),
        "thistle" => (216, 191, 216),
        "tomato" => (255, 99, 71),
        "turquoise" => (64, 224, 208),
        "violet" => (238, 130, 238),
        "wheat" => (245, 222, 179),
        "white" => (255, 255, 255),
        "whitesmoke" => (245, 245, 245),
        "yellow" => (255, 255, 0),
        "yellowgreen" => (154, 205, 50),
        _ => return None,
    };
    Some(Color::rgb(r, g, b))
}

impl Stylesheet {
    /// Parse an author stylesheet at \`base_path\`, appending rule order numbers to \`order_base\`.
    pub fn parse(css: &str, base_path: &str, limits: &Limits, order_base: &mut u32) -> Self {
        let cleaned = strip_comments(css);
        let cap = usize::try_from(limits.max_style_bytes).unwrap_or(usize::MAX);
        let end = cleaned.floor_char_boundary(cap);
        let mut parser = SheetParser {
            css: &cleaned,
            pos: 0,
            limits,
            base_path,
            order: order_base,
            sheet: Stylesheet::default(),
            imports_seen: FxHashSet::default(),
        };
        parser.parse_range(end, true, 0);
        parser.sheet
    }
}

/// Indexed cascade of rules from one or more stylesheets.
pub struct StyleIndex {
    rules: Vec<StyleRule>,
    by_id: FxHashMap<String, Vec<u32>>,
    by_class: FxHashMap<String, Vec<u32>>,
    by_tag: FxHashMap<String, Vec<u32>>,
    universal: Vec<u32>,
}

impl StyleIndex {
    /// Build an index over the given stylesheets, bounded by \`limits.max_style_rules\`.
    pub fn build(sheets: &[&Stylesheet], limits: &Limits) -> Self {
        let mut index = Self {
            rules: Vec::new(),
            by_id: FxHashMap::default(),
            by_class: FxHashMap::default(),
            by_tag: FxHashMap::default(),
            universal: Vec::new(),
        };
        for sheet in sheets {
            for rule in &sheet.rules {
                if index.rules.len() >= limits.max_style_rules {
                    return index;
                }
                let rule_id = u32::try_from(index.rules.len()).unwrap_or(u32::MAX);
                let Some(rightmost) = rule.selector.parts.last() else {
                    continue;
                };
                if let Some(id) = &rightmost.id {
                    index.by_id.entry(id.clone()).or_default().push(rule_id);
                } else if let Some(class) = rightmost.classes.first() {
                    let bucket = index.by_class.entry(class.clone()).or_default();
                    if bucket.last() != Some(&rule_id) {
                        bucket.push(rule_id);
                    }
                } else if let Some(tag) = &rightmost.tag {
                    index.by_tag.entry(tag.clone()).or_default().push(rule_id);
                } else {
                    index.universal.push(rule_id);
                }
                index.rules.push(rule.clone());
            }
        }
        index
    }

    /// Compute the style of an element from its parent style, author rules, and inline style.
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        &self,
        node: Node<'_, '_>,
        tag: &str,
        parent: &ComputedStyle,
        inline_style: Option<&str>,
        base_path: &str,
        viewport: Option<(f32, f32)>,
        apply_author: bool,
    ) -> ComputedStyle {
        let tag_lower = tag.to_ascii_lowercase();
        let mut style = ComputedStyle::inherit_from(parent);
        apply_ua_defaults(&mut style, node, &tag_lower);
        apply_always_attrs(&mut style, node);

        let mut matched: Vec<u32> = Vec::new();
        let mut inline_decls: Vec<Declaration> = Vec::new();
        if apply_author {
            if is_html_element(node) {
                apply_presentational_attrs(&mut style, node, &tag_lower);
            }
            collect_and_sort_rules(self, node, &tag_lower, &mut matched);
            if let Some(inline) = inline_style {
                inline_decls = parse_declarations(inline);
            }
        }

        let parent_fs = parent.font_size_pt.clamp(4.0, 96.0);
        let mut final_fs = style.font_size_pt.clamp(4.0, 96.0);
        // Determine the final font size first so other em-based properties resolve against it.
        for phase in 0..4u8 {
            let mut scan = |decl: &Declaration| {
                let candidate = match decl.name.as_str() {
                    "font-size" => parse_font_size(&decl.value, parent_fs, viewport),
                    "font" => parse_font_shorthand(&decl.value, parent_fs, viewport).map(|f| f.size_pt),
                    _ => None,
                };
                if let Some(size) = candidate {
                    final_fs = size.clamp(4.0, 96.0);
                }
            };
            match phase {
                0 => {
                    for &idx in &matched {
                        if let Some(rule) = self.rules.get(idx as usize) {
                            for decl in rule.decls.iter().filter(|d| !d.important) {
                                scan(decl);
                            }
                        }
                    }
                }
                1 => {
                    for decl in inline_decls.iter().filter(|d| !d.important) {
                        scan(decl);
                    }
                }
                2 => {
                    for &idx in &matched {
                        if let Some(rule) = self.rules.get(idx as usize) {
                            for decl in rule.decls.iter().filter(|d| d.important) {
                                scan(decl);
                            }
                        }
                    }
                }
                _ => {
                    for decl in inline_decls.iter().filter(|d| d.important) {
                        scan(decl);
                    }
                }
            }
        }

        let color_transparent = style.color.is_some_and(|c| c.is_transparent());
        let mut ctx = ApplyCtx {
            base_path,
            viewport,
            parent_fs,
            root_fs: NOMINAL_ROOT_PT,
            font_size: final_fs,
            color_transparent,
            visibility_hidden: style.transparent_text && !color_transparent,
        };

        for phase in 0..4u8 {
            match phase {
                0 => {
                    for &idx in &matched {
                        if let Some(rule) = self.rules.get(idx as usize) {
                            ctx.base_path = &rule.base_path;
                            for decl in rule.decls.iter().filter(|d| !d.important) {
                                apply_declaration(&mut style, &mut ctx, &decl.name, &decl.value);
                            }
                        }
                    }
                }
                1 => {
                    ctx.base_path = base_path;
                    for decl in inline_decls.iter().filter(|d| !d.important) {
                        apply_declaration(&mut style, &mut ctx, &decl.name, &decl.value);
                    }
                }
                2 => {
                    for &idx in &matched {
                        if let Some(rule) = self.rules.get(idx as usize) {
                            ctx.base_path = &rule.base_path;
                            for decl in rule.decls.iter().filter(|d| d.important) {
                                apply_declaration(&mut style, &mut ctx, &decl.name, &decl.value);
                            }
                        }
                    }
                }
                _ => {
                    ctx.base_path = base_path;
                    for decl in inline_decls.iter().filter(|d| d.important) {
                        apply_declaration(&mut style, &mut ctx, &decl.name, &decl.value);
                    }
                }
            }
        }
        style.transparent_text = ctx.color_transparent || ctx.visibility_hidden;
        clamp_style(&mut style, parent_fs);
        style
    }
}

fn is_html_element(node: Node<'_, '_>) -> bool {
    match node.tag_name().namespace() {
        None => true,
        Some(ns) => ns == XHTML_NS,
    }
}

fn attr_ci<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    for attr in node.attributes() {
        if attr.name().eq_ignore_ascii_case(name) {
            return Some(attr.value());
        }
    }
    None
}

fn collect_and_sort_rules(index: &StyleIndex, node: Node<'_, '_>, tag_lower: &str, out: &mut Vec<u32>) {
    if let Some(id) = node.attribute("id")
        && let Some(list) = index.by_id.get(id)
    {
        out.extend_from_slice(list);
    }
    if let Some(class_attr) = node.attribute("class") {
        let mut tokens = class_attr.split_ascii_whitespace().peekable();
        if let Some(first) = tokens.next() {
            if let Some(list) = index.by_class.get(first) {
                out.extend_from_slice(list);
            }
            if tokens.peek().is_some() {
                let mut seen = FxHashSet::default();
                seen.insert(first);
                for class in tokens {
                    if seen.insert(class)
                        && let Some(list) = index.by_class.get(class)
                    {
                        out.extend_from_slice(list);
                    }
                }
            }
        }
    }
    if let Some(list) = index.by_tag.get(tag_lower) {
        out.extend_from_slice(list);
    }
    out.extend_from_slice(&index.universal);
    // Each rule is indexed in one bucket only and class tokens are deduplicated,
    // so the total collected here cannot exceed the number of rules.
    debug_assert!(out.len() <= index.rules.len());
    out.sort_unstable();
    out.dedup();
    out.retain(|&idx| {
        index
            .rules
            .get(idx as usize)
            .is_some_and(|rule| matches_node(&rule.selector, node))
    });
    out.sort_by(|&a, &b| {
        let Some(ra) = index.rules.get(a as usize) else {
            return std::cmp::Ordering::Equal;
        };
        let Some(rb) = index.rules.get(b as usize) else {
            return std::cmp::Ordering::Equal;
        };
        ra.specificity.cmp(&rb.specificity).then(ra.order.cmp(&rb.order))
    });
}

struct ApplyCtx<'a> {
    base_path: &'a str,
    viewport: Option<(f32, f32)>,
    parent_fs: f32,
    root_fs: f32,
    font_size: f32,
    color_transparent: bool,
    visibility_hidden: bool,
}

fn apply_ua_defaults(style: &mut ComputedStyle, node: Node<'_, '_>, tag: &str) {
    let href = node.attribute("href").is_some();
    match tag {
        "html" | "body" => style.display = Display::Block,
        "head" | "style" | "script" | "title" | "meta" | "link" | "template" => style.display = Display::None,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            style.display = Display::Block;
            style.font_weight = 700;
            style.line_height = Some(1.2);
            style.break_after = BreakRule::Avoid;
            let (size, top_em, bottom_em) = match tag {
                "h1" => (2.0, 0.55, 0.30),
                "h2" => (1.5, 0.50, 0.25),
                "h3" => (1.25, 0.45, 0.20),
                "h4" => (1.1, 0.40, 0.20),
                "h5" => (1.0, 0.40, 0.20),
                _ => (0.9, 0.40, 0.20),
            };
            style.font_size_pt = (NOMINAL_ROOT_PT * size).clamp(4.0, 96.0);
            let fs = style.font_size_pt;
            style.margin.top = fs * top_em;
            style.margin.bottom = fs * bottom_em;
        }
        "p" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.5 * fs;
            style.margin.bottom = 0.5 * fs;
        }
        "blockquote" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.8 * fs;
            style.margin.bottom = 0.8 * fs;
            style.margin.left = 1.8 * fs;
            style.margin.right = 1.8 * fs;
        }
        "pre" => {
            style.display = Display::Block;
            style.is_monospace = true;
            style.font_families = vec!["monospace".to_string()];
            style.font_size_pt = (style.font_size_pt * 0.88).clamp(4.0, 96.0);
            style.white_space = WhiteSpace::PreWrap;
            let fs = style.font_size_pt;
            style.margin.top = 0.8 * fs;
            style.margin.bottom = 0.8 * fs;
        }
        "code" | "kbd" | "samp" | "tt" => {
            style.display = Display::Inline;
            style.is_monospace = true;
            style.font_families = vec!["monospace".to_string()];
            style.font_size_pt = (style.font_size_pt * 0.9).clamp(4.0, 96.0);
        }
        "b" | "strong" => {
            style.display = Display::Inline;
            style.font_weight = 700;
        }
        "i" | "em" | "cite" | "var" | "dfn" => {
            style.display = Display::Inline;
            style.font_style = FontStyle::Italic;
        }
        "u" | "ins" => {
            style.display = Display::Inline;
            style.underline = true;
        }
        "s" | "strike" | "del" => {
            style.display = Display::Inline;
            style.line_through = true;
        }
        "sup" => {
            style.display = Display::Inline;
            style.font_size_pt = (style.font_size_pt * 0.72).clamp(4.0, 96.0);
            style.vertical_align = VerticalAlign::Super;
        }
        "sub" => {
            style.display = Display::Inline;
            style.font_size_pt = (style.font_size_pt * 0.72).clamp(4.0, 96.0);
            style.vertical_align = VerticalAlign::Sub;
        }
        "small" => {
            style.display = Display::Inline;
            style.font_size_pt = (style.font_size_pt * 0.85).clamp(4.0, 96.0);
        }
        "big" => {
            style.display = Display::Inline;
            style.font_size_pt = (style.font_size_pt * 1.15).clamp(4.0, 96.0);
        }
        "a" => {
            style.display = Display::Inline;
            if href {
                style.underline = true;
                style.color = Some(Color::rgb(0x16, 0x5B, 0x94));
            }
        }
        "ul" | "ol" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.5 * fs;
            style.margin.bottom = 0.5 * fs;
            style.padding.left = 1.8 * fs;
            if tag == "ol" {
                style.list_style = ListStyle::Decimal;
            } else {
                let mut ancestors = 0usize;
                let mut cur = node.parent_element();
                while let Some(parent) = cur {
                    if parent.is_element() && parent.tag_name().name().eq_ignore_ascii_case("ul") {
                        ancestors += 1;
                    }
                    cur = parent.parent_element();
                }
                style.list_style = match ancestors {
                    0 => ListStyle::Disc,
                    1 => ListStyle::Circle,
                    _ => ListStyle::Square,
                };
            }
        }
        "li" => style.display = Display::ListItem,
        "dl" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.5 * fs;
            style.margin.bottom = 0.5 * fs;
        }
        "dt" => {
            style.display = Display::Block;
            style.font_weight = 700;
        }
        "dd" => {
            style.display = Display::Block;
            style.margin.left = 1.8 * style.font_size_pt;
        }
        "hr" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.9 * fs;
            style.margin.bottom = 0.9 * fs;
        }
        "figure" => {
            style.display = Display::Block;
            let fs = style.font_size_pt;
            style.margin.top = 0.9 * fs;
            style.margin.bottom = 0.9 * fs;
            style.break_inside = BreakRule::Avoid;
        }
        "figcaption" => {
            style.display = Display::Block;
            style.font_size_pt = (style.font_size_pt * 0.88).clamp(4.0, 96.0);
            style.font_style = FontStyle::Italic;
            style.text_align = TextAlign::Center;
            style.text_align_explicit = true;
        }
        "table" => style.display = Display::Table,
        "thead" => style.display = Display::TableHeaderGroup,
        "tbody" => style.display = Display::TableRowGroup,
        "tfoot" => style.display = Display::TableFooterGroup,
        "tr" => style.display = Display::TableRow,
        "td" => {
            style.display = Display::TableCell;
            style.padding.top = 3.0;
            style.padding.bottom = 3.0;
            style.padding.left = 5.0;
            style.padding.right = 5.0;
        }
        "th" => {
            style.display = Display::TableCell;
            style.font_weight = 700;
            style.text_align = TextAlign::Center;
            style.text_align_explicit = true;
            style.padding.top = 3.0;
            style.padding.bottom = 3.0;
            style.padding.left = 5.0;
            style.padding.right = 5.0;
        }
        "caption" => {
            style.display = Display::TableCaption;
            style.text_align = TextAlign::Center;
            style.text_align_explicit = true;
        }
        "center" => {
            style.display = Display::Block;
            style.text_align = TextAlign::Center;
            style.text_align_explicit = true;
        }
        "div" | "section" | "article" | "aside" | "header" | "footer" | "nav" | "main" | "address"
        | "fieldset" | "form" | "hgroup" | "details" | "summary" | "menu" | "dir" | "noscript" | "legend" => {
            style.display = Display::Block;
        }
        "svg" => style.display = Display::InlineBlock,
        "img" | "br" | "wbr" | "span" | "abbr" | "bdi" | "bdo" | "data" | "mark" | "q" | "rp" | "rt" | "ruby"
        | "time" | "label" | "button" | "input" | "select" | "textarea" | "output" | "font" | "blink" | "nobr" => {
            style.display = Display::Inline;
        }
        _ => style.display = Display::Inline,
    }
}

fn apply_always_attrs(style: &mut ComputedStyle, node: Node<'_, '_>) {
    if node.attribute("hidden").is_some() {
        style.display = Display::None;
    }
    if let Some(dir) = node.attribute("dir") {
        let value = dir.trim();
        if value.eq_ignore_ascii_case("ltr") {
            style.direction = Direction::Ltr;
        } else if value.eq_ignore_ascii_case("rtl") {
            style.direction = Direction::Rtl;
        } else if value.eq_ignore_ascii_case("auto") {
            style.direction = Direction::Auto;
        }
    }
    if let Some(lang) = node.attribute("lang") {
        let trimmed = lang.trim();
        if !trimmed.is_empty() {
            style.lang = Some(trimmed.to_string());
        }
    }
}

fn parse_html_dimension(value: &str) -> Option<Dim> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pct) = trimmed.strip_suffix('%') {
        let n = parse_number(pct)?;
        return Some(Dim::Percent(n.clamp(0.0, 1000.0)));
    }
    let n = parse_number(trimmed)?;
    Some(Dim::Pt((n * 0.75).clamp(0.0, 20_000.0)))
}

fn apply_presentational_attrs(style: &mut ComputedStyle, node: Node<'_, '_>, tag: &str) {
    if let Some(align) = attr_ci(node, "align") {
        let value = align.trim();
        let lower = value.to_ascii_lowercase();
        if tag == "img" && (lower == "left" || lower == "right") {
            style.float = if lower == "left" { FloatSide::Left } else { FloatSide::Right };
        } else {
            match lower.as_str() {
                "left" => {
                    style.text_align = TextAlign::Left;
                    style.text_align_explicit = true;
                }
                "right" => {
                    style.text_align = TextAlign::Right;
                    style.text_align_explicit = true;
                }
                "center" | "middle" => {
                    style.text_align = TextAlign::Center;
                    style.text_align_explicit = true;
                }
                "justify" => {
                    style.text_align = TextAlign::Justify;
                    style.text_align_explicit = true;
                }
                "start" => {
                    style.text_align = TextAlign::Start;
                    style.text_align_explicit = true;
                }
                "end" => {
                    style.text_align = TextAlign::End;
                    style.text_align_explicit = true;
                }
                _ => {}
            }
        }
    }
    if let Some(bgcolor) = attr_ci(node, "bgcolor")
        && let Some(color) = parse_color(bgcolor)
    {
        style.background_color = Some(color);
    }
    if let Some(color_text) = attr_ci(node, "color")
        && let Some(color) = parse_color(color_text)
    {
        style.color = Some(color);
        style.transparent_text = color.is_transparent();
    }
    if let Some(width) = attr_ci(node, "width")
        && let Some(dim) = parse_html_dimension(width)
    {
        style.width = Some(dim);
    }
    if let Some(height) = attr_ci(node, "height")
        && let Some(dim) = parse_html_dimension(height)
    {
        style.height = Some(dim);
    }
    if let Some(border) = attr_ci(node, "border")
        && let Some(n) = parse_number(border)
    {
        let width = (n * 0.75).clamp(0.0, 24.0);
        let edge = BorderEdge {
            width_pt: width,
            style: if width > 0.0 { BorderStyle::Solid } else { BorderStyle::None },
            color: None,
        };
        style.border.top = edge;
        style.border.right = edge;
        style.border.bottom = edge;
        style.border.left = edge;
    }
    if let Some(cellpadding) = attr_ci(node, "cellpadding")
        && let Some(n) = parse_number(cellpadding)
    {
        let value = (n * 0.75).clamp(0.0, 288.0);
        style.padding.top = value;
        style.padding.right = value;
        style.padding.bottom = value;
        style.padding.left = value;
    }
    if let Some(cellspacing) = attr_ci(node, "cellspacing")
        && let Some(n) = parse_number(cellspacing)
    {
        style.border_spacing_pt = (n * 0.75).clamp(0.0, 72.0);
    }
    if let Some(valign) = attr_ci(node, "valign") {
        let value = valign.trim();
        if value.eq_ignore_ascii_case("top") {
            style.vertical_align = VerticalAlign::Top;
        } else if value.eq_ignore_ascii_case("middle") {
            style.vertical_align = VerticalAlign::Middle;
        } else if value.eq_ignore_ascii_case("bottom") {
            style.vertical_align = VerticalAlign::Bottom;
        } else if value.eq_ignore_ascii_case("baseline") {
            style.vertical_align = VerticalAlign::Baseline;
        }
    }
}

fn parse_families(value: &str) -> Vec<String> {
    let mut families = Vec::new();
    for part in split_top_level(value, ',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let name = unquote(trimmed);
        let lower = name.to_ascii_lowercase();
        let normalized = if matches!(
            lower.as_str(),
            "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui"
        ) {
            lower
        } else {
            name.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        if !normalized.is_empty() {
            families.push(normalized);
        }
    }
    families
}

struct FontShorthand {
    style: FontStyle,
    weight: u16,
    small_caps: bool,
    size_pt: f32,
    line_height: Option<f32>,
    families: Vec<String>,
}

fn looks_like_font_size(token: &str) -> bool {
    let t = token.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "xxx-large" | "smaller" | "larger"
    ) {
        return true;
    }
    if lower.contains('%') {
        return true;
    }
    let mut end = 0usize;
    let bytes = lower.as_bytes();
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end += 1;
    }
    while let Some(&byte) = bytes.get(end) {
        if byte.is_ascii_digit() || byte == b'.' {
            end += 1;
        } else {
            break;
        }
    }
    end > 0 && end < lower.len() && !matches!(bytes.first(), Some(b'+' | b'-' | b'.'))
}

fn parse_font_shorthand(value: &str, parent_fs: f32, viewport: Option<(f32, f32)>) -> Option<FontShorthand> {
    let tokens = split_ws_top(value);
    if tokens.is_empty() {
        return None;
    }
    let mut found: Option<(usize, f32, Option<String>)> = None;
    for (idx, token) in tokens.iter().enumerate() {
        let parts = split_top_level(token, '/');
        let size_part = parts.first().copied()?.trim();
        if !looks_like_font_size(size_part) {
            continue;
        }
        let Some(size_pt) = parse_font_size(size_part, parent_fs, viewport) else {
            continue;
        };
        let inline_lh = match parts.len() {
            1 => None,
            2 => parts.get(1).map(|s| s.trim().to_string()),
            _ => return None,
        };
        found = Some((idx, size_pt, inline_lh));
        break;
    }
    let (size_idx, size_pt, inline_lh) = found?;
    let mut lh_spec = inline_lh;
    let mut family_start = size_idx + 1;
    if lh_spec.is_none()
        && let Some(token) = tokens.get(family_start)
        && let Some(rest) = token.strip_prefix('/')
    {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            lh_spec = tokens.get(family_start + 1).map(|s| s.to_string());
            family_start += 2;
        } else {
            lh_spec = Some(trimmed.to_string());
            family_start += 1;
        }
    }
    let mut family_text = String::new();
    for (idx, token) in tokens.iter().enumerate().skip(family_start) {
        if idx > family_start {
            family_text.push(' ');
        }
        family_text.push_str(token);
    }
    let families = parse_families(&family_text);
    if families.is_empty() {
        return None;
    }
    let line_height = match lh_spec {
        None => None,
        Some(spec) => {
            if spec.eq_ignore_ascii_case("normal") {
                None
            } else {
                Some(parse_line_height_ratio(&spec, size_pt, viewport)?)
            }
        }
    };
    let mut style = FontStyle::Normal;
    let mut weight = 400u16;
    let mut small_caps = false;
    for token in tokens.iter().take(size_idx) {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "italic" | "oblique" => style = FontStyle::Italic,
            "small-caps" => small_caps = true,
            "bold" | "bolder" => weight = 700,
            "lighter" => weight = 300,
            "normal" => {}
            _ => {
                if let Ok(n) = lower.parse::<f32>()
                    && n.is_finite()
                {
                    weight = n.round().clamp(100.0, 900.0) as u16;
                }
            }
        }
    }
    Some(FontShorthand {
        style,
        weight,
        small_caps,
        size_pt,
        line_height,
        families,
    })
}

fn parse_line_height_ratio(value: &str, font_size: f32, viewport: Option<(f32, f32)>) -> Option<f32> {
    let trimmed = value.trim();
    if let Ok(n) = trimmed.parse::<f32>() {
        if n.is_finite() {
            return Some(n);
        }
        return None;
    }
    let pt = parse_pt(trimmed, font_size, NOMINAL_ROOT_PT, viewport, font_size)?;
    if font_size > 0.0 { Some(pt / font_size) } else { None }
}

fn parse_border_style(token: &str) -> Option<BorderStyle> {
    let lower = token.trim().to_ascii_lowercase();
    match lower.as_str() {
        "none" | "hidden" => Some(BorderStyle::None),
        "solid" | "groove" | "ridge" | "inset" | "outset" => Some(BorderStyle::Solid),
        "dashed" => Some(BorderStyle::Dashed),
        "dotted" => Some(BorderStyle::Dotted),
        "double" => Some(BorderStyle::Double),
        _ => None,
    }
}

fn parse_border_width(
    token: &str,
    em: f32,
    root: f32,
    viewport: Option<(f32, f32)>,
) -> Option<f32> {
    let lower = token.trim().to_ascii_lowercase();
    match lower.as_str() {
        "thin" => Some(0.75),
        "medium" => Some(2.25),
        "thick" => Some(3.75),
        _ => {
            match parse_len_value(token, em, root, viewport)? {
                LenVal::Pt(v) if v.is_finite() => Some(v.max(0.0)),
                _ => None,
            }
        }
    }
}

fn border_edge_mut(style: &mut ComputedStyle, side: usize) -> &mut BorderEdge {
    match side {
        0 => &mut style.border.top,
        1 => &mut style.border.right,
        2 => &mut style.border.bottom,
        _ => &mut style.border.left,
    }
}

fn apply_border_side(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, side: Option<usize>, value: &str) {
    let tokens = split_ws_top(value);
    if tokens.is_empty() {
        return;
    }
    let mut width: Option<f32> = None;
    let mut border_style: Option<BorderStyle> = None;
    let mut color: Option<Color> = None;
    let mut any = false;
    for token in tokens {
        if let Some(w) = parse_border_width(token, ctx.font_size, ctx.root_fs, ctx.viewport) {
            width = Some(w);
            any = true;
            continue;
        }
        if let Some(s) = parse_border_style(token) {
            border_style = Some(s);
            any = true;
            continue;
        }
        if let Some(c) = parse_color(token) {
            color = Some(c);
            any = true;
        }
    }
    if !any {
        return;
    }
    let st = border_style.unwrap_or(BorderStyle::None);
    let w = width.unwrap_or(if st == BorderStyle::None { 0.0 } else { 2.25 });
    let edge = BorderEdge {
        width_pt: w,
        style: st,
        color,
    };
    match side {
        Some(s) => *border_edge_mut(style, s) = edge,
        None => {
            style.border.top = edge;
            style.border.right = edge;
            style.border.bottom = edge;
            style.border.left = edge;
        }
    }
}

fn parse_list_style_keyword(token: &str) -> Option<ListStyle> {
    let lower = token.trim().to_ascii_lowercase();
    match lower.as_str() {
        "disc" => Some(ListStyle::Disc),
        "circle" => Some(ListStyle::Circle),
        "square" => Some(ListStyle::Square),
        "decimal" => Some(ListStyle::Decimal),
        "decimal-leading-zero" => Some(ListStyle::DecimalLeadingZero),
        "lower-alpha" | "lower-latin" => Some(ListStyle::LowerAlpha),
        "upper-alpha" | "upper-latin" => Some(ListStyle::UpperAlpha),
        "lower-roman" => Some(ListStyle::LowerRoman),
        "upper-roman" => Some(ListStyle::UpperRoman),
        "none" => Some(ListStyle::None),
        _ => None,
    }
}

fn parse_bg_size(value: &str, ctx: &ApplyCtx<'_>) -> Option<BgSize> {
    let layer = split_top_level(value, ',').first().copied().unwrap_or(value).trim();
    let tokens = split_ws_top(layer);
    let first = tokens.first()?;
    if first.eq_ignore_ascii_case("cover") {
        return Some(BgSize::Cover);
    }
    if first.eq_ignore_ascii_case("contain") {
        return Some(BgSize::Contain);
    }
    let parse_dim = |tok: &str| -> Option<Option<Dim>> {
        if tok.eq_ignore_ascii_case("auto") {
            return Some(None);
        }
        match parse_len_value(tok, ctx.font_size, ctx.root_fs, ctx.viewport)? {
            LenVal::Pt(v) => Some(Some(Dim::Pt(v.clamp(0.0, 20_000.0)))),
            LenVal::Percent(p) => Some(Some(Dim::Percent(p.clamp(0.0, 1000.0)))),
        }
    };
    let width = parse_dim(first)?;
    let height = tokens.get(1).and_then(|tok| parse_dim(tok)).flatten();
    if width.is_none() && height.is_none() {
        Some(BgSize::Auto)
    } else {
        Some(BgSize::Explicit(width, height))
    }
}

fn apply_margin_shorthand(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, value: &str) {
    let tokens = split_ws_top(value);
    let Some(vals) = four(&tokens) else {
        return;
    };
    let basis = ctx.viewport.map(|v| v.0).unwrap_or(420.0);
    let mut edges = [0.0f32; 4];
    let mut autos = [false; 4];
    for (idx, tok) in vals.iter().enumerate() {
        if tok.eq_ignore_ascii_case("auto") {
            autos[idx] = true;
            continue;
        }
        let Some(v) = parse_pt(tok, ctx.font_size, ctx.root_fs, ctx.viewport, basis) else {
            return;
        };
        edges[idx] = v;
    }
    style.margin.top = edges[0];
    style.margin.right = edges[1];
    style.margin.bottom = edges[2];
    style.margin.left = edges[3];
    style.margin_right_auto = autos[1];
    style.margin_left_auto = autos[3];
}

fn apply_margin_side(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, side: usize, value: &str) {
    let basis = ctx.viewport.map(|v| v.0).unwrap_or(420.0);
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        let target = match side {
            0 => &mut style.margin.top,
            1 => &mut style.margin.right,
            2 => &mut style.margin.bottom,
            _ => &mut style.margin.left,
        };
        *target = 0.0;
        if side == 1 {
            style.margin_right_auto = true;
        } else if side == 3 {
            style.margin_left_auto = true;
        }
        return;
    }
    let Some(v) = parse_pt(trimmed, ctx.font_size, ctx.root_fs, ctx.viewport, basis) else {
        return;
    };
    match side {
        0 => style.margin.top = v,
        1 => {
            style.margin.right = v;
            style.margin_right_auto = false;
        }
        2 => style.margin.bottom = v,
        _ => {
            style.margin.left = v;
            style.margin_left_auto = false;
        }
    }
}

fn apply_padding_shorthand(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, value: &str) {
    let tokens = split_ws_top(value);
    let Some(vals) = four(&tokens) else {
        return;
    };
    let basis = ctx.viewport.map(|v| v.0).unwrap_or(420.0);
    let mut edges = [0.0f32; 4];
    for (idx, tok) in vals.iter().enumerate() {
        if tok.eq_ignore_ascii_case("auto") {
            return;
        }
        let Some(v) = parse_pt(tok, ctx.font_size, ctx.root_fs, ctx.viewport, basis) else {
            return;
        };
        edges[idx] = v.max(0.0);
    }
    style.padding.top = edges[0];
    style.padding.right = edges[1];
    style.padding.bottom = edges[2];
    style.padding.left = edges[3];
}

fn apply_padding_side(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, side: usize, value: &str) {
    let basis = ctx.viewport.map(|v| v.0).unwrap_or(420.0);
    let Some(v) = parse_pt(value, ctx.font_size, ctx.root_fs, ctx.viewport, basis) else {
        return;
    };
    let v = v.max(0.0);
    match side {
        0 => style.padding.top = v,
        1 => style.padding.right = v,
        2 => style.padding.bottom = v,
        _ => style.padding.left = v,
    }
}

fn apply_border_width_shorthand(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, value: &str) {
    let tokens = split_ws_top(value);
    let Some(vals) = four(&tokens) else {
        return;
    };
    let mut widths = [0.0f32; 4];
    for (idx, tok) in vals.iter().enumerate() {
        let Some(w) = parse_border_width(tok, ctx.font_size, ctx.root_fs, ctx.viewport) else {
            return;
        };
        widths[idx] = w;
    }
    style.border.top.width_pt = widths[0];
    style.border.right.width_pt = widths[1];
    style.border.bottom.width_pt = widths[2];
    style.border.left.width_pt = widths[3];
}

fn apply_border_style_shorthand(style: &mut ComputedStyle, value: &str) {
    let tokens = split_ws_top(value);
    let Some(vals) = four(&tokens) else {
        return;
    };
    let mut styles = [BorderStyle::None; 4];
    for (idx, tok) in vals.iter().enumerate() {
        let Some(s) = parse_border_style(tok) else {
            return;
        };
        styles[idx] = s;
    }
    style.border.top.style = styles[0];
    style.border.right.style = styles[1];
    style.border.bottom.style = styles[2];
    style.border.left.style = styles[3];
}

fn apply_border_color_shorthand(style: &mut ComputedStyle, value: &str) {
    let tokens = split_ws_top(value);
    let Some(vals) = four(&tokens) else {
        return;
    };
    let mut colors = [None; 4];
    for (idx, tok) in vals.iter().enumerate() {
        let Some(c) = parse_color(tok) else {
            return;
        };
        colors[idx] = Some(c);
    }
    style.border.top.color = colors[0];
    style.border.right.color = colors[1];
    style.border.bottom.color = colors[2];
    style.border.left.color = colors[3];
}

fn apply_background_shorthand(style: &mut ComputedStyle, ctx: &ApplyCtx<'_>, value: &str) {
    style.background_color = None;
    style.background_image = None;
    style.background_size = BgSize::Auto;
    let layers = split_top_level(value, '/');
    if layers.len() > 1
        && let Some(size_part) = layers.get(1)
        && let Some(size) = parse_bg_size(size_part, ctx)
    {
        style.background_size = size;
    }
    if let Some(url) = find_urls(value).first()
        && let Some(resolved) = resolve_asset_url(url, ctx.base_path)
    {
        style.background_image = Some(resolved);
    }
    for token in split_ws_top(value) {
        if token.as_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"url(")) {
            continue;
        }
        if let Some(color) = parse_color(token) {
            style.background_color = Some(color);
        }
    }
}

fn apply_break_value(value: &str, is_inside: bool) -> Option<BreakRule> {
    let lower = value.trim().to_ascii_lowercase();
    let rule = match lower.as_str() {
        "auto" => BreakRule::Auto,
        "avoid" | "avoid-page" | "avoid-column" | "avoid-region" | "avoid-line" => BreakRule::Avoid,
        "page" | "always" | "left" | "right" | "recto" | "verso" => {
            if is_inside {
                return None;
            }
            BreakRule::Page
        }
        _ => return None,
    };
    Some(rule)
}

fn apply_declaration(style: &mut ComputedStyle, ctx: &mut ApplyCtx<'_>, name: &str, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    let em = ctx.font_size;
    let root = ctx.root_fs;
    let viewport = ctx.viewport;
    match name {
        "display" => {
            let lower = trimmed.to_ascii_lowercase();
            let display = match lower.as_str() {
                "block" | "flex" | "grid" | "flow-root" => Some(Display::Block),
                "inline" | "run-in" => Some(Display::Inline),
                "inline-block" | "inline-flex" | "inline-grid" => Some(Display::InlineBlock),
                "list-item" => Some(Display::ListItem),
                "table" | "inline-table" => Some(Display::Table),
                "table-row" => Some(Display::TableRow),
                "table-cell" => Some(Display::TableCell),
                "table-header-group" => Some(Display::TableHeaderGroup),
                "table-row-group" => Some(Display::TableRowGroup),
                "table-footer-group" => Some(Display::TableFooterGroup),
                "table-caption" => Some(Display::TableCaption),
                "none" => Some(Display::None),
                _ => None,
            };
            if let Some(d) = display {
                style.display = d;
            }
        }
        "font-family" => {
            let families = parse_families(trimmed);
            if !families.is_empty() {
                style.is_monospace = families.iter().any(|f| f.eq_ignore_ascii_case("monospace"));
                style.font_families = families;
            }
        }
        "font-size" => {
            if let Some(size) = parse_font_size(trimmed, ctx.parent_fs, viewport) {
                style.font_size_pt = size;
            }
        }
        "font-weight" => {
            style.font_weight = parse_font_weight(trimmed, style.font_weight);
        }
        "font-style" => {
            let lower = trimmed.to_ascii_lowercase();
            if lower == "italic" || lower == "oblique" {
                style.font_style = FontStyle::Italic;
            } else if lower == "normal" {
                style.font_style = FontStyle::Normal;
            }
        }
        "font-variant" => {
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("small-caps") {
                style.small_caps = true;
            } else if lower == "normal" || lower == "none" {
                style.small_caps = false;
            }
        }
        "font-variant-caps" => {
            let lower = trimmed.to_ascii_lowercase();
            if matches!(lower.as_str(), "small-caps" | "all-small-caps") {
                style.small_caps = true;
            } else if lower == "normal" {
                style.small_caps = false;
            }
        }
        "line-height" => {
            if trimmed.eq_ignore_ascii_case("normal") {
                style.line_height = None;
            } else if let Some(ratio) = parse_line_height_ratio(trimmed, em, viewport)
                && ratio.is_finite()
            {
                style.line_height = Some(ratio.clamp(0.8, 4.0));
            }
        }
        "letter-spacing" => {
            if trimmed.eq_ignore_ascii_case("normal") {
                style.letter_spacing_pt = 0.0;
            } else if let Some(v) = parse_pt(trimmed, em, root, viewport, 0.0)
                && v.is_finite()
            {
                style.letter_spacing_pt = v.clamp(-72.0, 72.0);
            }
        }
        "word-spacing" => {
            if trimmed.eq_ignore_ascii_case("normal") {
                style.word_spacing_pt = 0.0;
            } else if let Some(v) = parse_pt(trimmed, em, root, viewport, 0.0)
                && v.is_finite()
            {
                style.word_spacing_pt = v.clamp(-288.0, 288.0);
            }
        }
        "color" => {
            if let Some(color) = parse_color(trimmed) {
                style.color = Some(color);
                ctx.color_transparent = color.is_transparent();
            }
        }
        "background-color" => {
            if let Some(color) = parse_color(trimmed) {
                style.background_color = Some(color);
            }
        }
        "background-image" => {
            if trimmed.eq_ignore_ascii_case("none") {
                style.background_image = None;
            } else if let Some(url) = find_urls(trimmed).first() {
                style.background_image = resolve_asset_url(url, ctx.base_path);
            }
        }
        "background-size" => {
            if let Some(size) = parse_bg_size(trimmed, ctx) {
                style.background_size = size;
            }
        }
        "background" => apply_background_shorthand(style, ctx, trimmed),
        "text-align" => {
            let lower = trimmed.to_ascii_lowercase();
            let align = match lower.as_str() {
                "left" => Some(TextAlign::Left),
                "right" => Some(TextAlign::Right),
                "center" => Some(TextAlign::Center),
                "justify" => Some(TextAlign::Justify),
                "start" => Some(TextAlign::Start),
                "end" => Some(TextAlign::End),
                _ => None,
            };
            if let Some(a) = align {
                style.text_align = a;
                style.text_align_explicit = true;
            }
        }
        "text-indent" => {
            let basis = viewport.map(|v| v.0).unwrap_or(420.0);
            if let Some(v) = parse_pt(trimmed, em, root, viewport, basis)
                && v.is_finite()
            {
                style.text_indent_pt = v.clamp(-288.0, 288.0);
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let mut underline = false;
            let mut line_through = false;
            let mut any = false;
            for token in split_ws_top(trimmed) {
                let lower = token.to_ascii_lowercase();
                match lower.as_str() {
                    "none" => {
                        underline = false;
                        line_through = false;
                        any = true;
                    }
                    "underline" => {
                        underline = true;
                        any = true;
                    }
                    "line-through" => {
                        line_through = true;
                        any = true;
                    }
                    _ => {}
                }
            }
            if any {
                style.underline = underline;
                style.line_through = line_through;
            }
        }
        "text-transform" => {
            let lower = trimmed.to_ascii_lowercase();
            let transform = match lower.as_str() {
                "uppercase" => Some(TextTransform::Uppercase),
                "lowercase" => Some(TextTransform::Lowercase),
                "capitalize" => Some(TextTransform::Capitalize),
                "none" => Some(TextTransform::None),
                _ => None,
            };
            if let Some(t) = transform {
                style.text_transform = t;
            }
        }
        "vertical-align" => {
            let lower = trimmed.to_ascii_lowercase();
            let align = match lower.as_str() {
                "baseline" => Some(VerticalAlign::Baseline),
                "super" => Some(VerticalAlign::Super),
                "sub" => Some(VerticalAlign::Sub),
                "middle" => Some(VerticalAlign::Middle),
                "top" | "text-top" => Some(VerticalAlign::Top),
                "bottom" | "text-bottom" => Some(VerticalAlign::Bottom),
                _ => None,
            };
            if let Some(a) = align {
                style.vertical_align = a;
            }
        }
        "white-space" => {
            let lower = trimmed.to_ascii_lowercase();
            let ws = match lower.as_str() {
                "normal" => Some(WhiteSpace::Normal),
                "nowrap" | "no-wrap" => Some(WhiteSpace::NoWrap),
                "pre" => Some(WhiteSpace::Pre),
                "pre-wrap" | "break-spaces" => Some(WhiteSpace::PreWrap),
                "pre-line" => Some(WhiteSpace::PreLine),
                _ => None,
            };
            if let Some(w) = ws {
                style.white_space = w;
            }
        }
        "hyphens" | "-epub-hyphens" | "-webkit-hyphens" => {
            let lower = trimmed.to_ascii_lowercase();
            let h = match lower.as_str() {
                "auto" => Some(Hyphens::Auto),
                "manual" => Some(Hyphens::Manual),
                "none" => Some(Hyphens::None),
                _ => None,
            };
            if let Some(h) = h {
                style.hyphens = h;
            }
        }
        "float" => {
            let lower = trimmed.to_ascii_lowercase();
            match lower.as_str() {
                "left" | "inline-start" => style.float = FloatSide::Left,
                "right" | "inline-end" => style.float = FloatSide::Right,
                "none" => style.float = FloatSide::None,
                _ => {}
            }
        }
        "clear" => {
            let lower = trimmed.to_ascii_lowercase();
            match lower.as_str() {
                "left" => style.clear = ClearSide::Left,
                "right" => style.clear = ClearSide::Right,
                "both" => style.clear = ClearSide::Both,
                "none" => style.clear = ClearSide::None,
                _ => {}
            }
        }
        "list-style" => {
            for token in split_ws_top(trimmed) {
                if let Some(ls) = parse_list_style_keyword(token) {
                    style.list_style = ls;
                    break;
                }
            }
        }
        "list-style-type" => {
            if let Some(ls) = parse_list_style_keyword(trimmed) {
                style.list_style = ls;
            }
        }
        "width" => {
            if trimmed.eq_ignore_ascii_case("auto") {
                style.width = None;
            } else if let Some(d) = parse_dim(trimmed, em, root, viewport) {
                style.width = Some(d);
            }
        }
        "min-width" => {
            if trimmed.eq_ignore_ascii_case("auto") {
                style.min_width = None;
            } else if let Some(d) = parse_dim(trimmed, em, root, viewport) {
                style.min_width = Some(d);
            }
        }
        "max-width" => {
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("auto") {
                style.max_width = None;
            } else if let Some(d) = parse_dim(trimmed, em, root, viewport) {
                style.max_width = Some(d);
            }
        }
        "height" => {
            if trimmed.eq_ignore_ascii_case("auto") {
                style.height = None;
            } else if let Some(d) = parse_dim(trimmed, em, root, viewport) {
                style.height = Some(d);
            }
        }
        "max-height" => {
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("auto") {
                style.max_height = None;
            } else if let Some(d) = parse_dim(trimmed, em, root, viewport) {
                style.max_height = Some(d);
            }
        }
        "break-before" | "page-break-before" | "-webkit-column-break-before" => {
            if let Some(rule) = apply_break_value(trimmed, false) {
                style.break_before = rule;
            }
        }
        "break-after" | "page-break-after" | "-webkit-column-break-after" => {
            if let Some(rule) = apply_break_value(trimmed, false) {
                style.break_after = rule;
            }
        }
        "break-inside" | "page-break-inside" | "-webkit-column-break-inside" => {
            if let Some(rule) = apply_break_value(trimmed, true) {
                style.break_inside = rule;
            }
        }
        "widows" | "orphans" => {
            if let Some(n) = parse_number(trimmed) {
                let clamped = n.round().clamp(1.0, 8.0) as u8;
                if name == "widows" {
                    style.widows = clamped;
                } else {
                    style.orphans = clamped;
                }
            }
        }
        "direction" => {
            let lower = trimmed.to_ascii_lowercase();
            match lower.as_str() {
                "ltr" => style.direction = Direction::Ltr,
                "rtl" => style.direction = Direction::Rtl,
                "auto" => style.direction = Direction::Auto,
                _ => {}
            }
        }
        "opacity" => {
            let parsed = if let Some(pct) = trimmed.strip_suffix('%') {
                parse_number(pct).map(|n| n / 100.0)
            } else {
                parse_number(trimmed)
            };
            if let Some(v) = parsed {
                style.opacity = v.clamp(0.0, 1.0);
            }
        }
        "position" => {
            let lower = trimmed.to_ascii_lowercase();
            match lower.as_str() {
                "static" => style.position = Position::Static,
                "relative" | "sticky" => style.position = Position::Relative,
                "absolute" | "fixed" => style.position = Position::Absolute,
                _ => {}
            }
        }
        "left" => style.left = parse_offset(trimmed, em, root, viewport),
        "top" => style.top = parse_offset(trimmed, em, root, viewport),
        "right" => style.right = parse_offset(trimmed, em, root, viewport),
        "bottom" => style.bottom = parse_offset(trimmed, em, root, viewport),
        "z-index" => {
            if trimmed.eq_ignore_ascii_case("auto") {
                style.z_index = 0;
            } else if let Some(n) = parse_number(trimmed) {
                style.z_index = n.round().clamp(-10_000.0, 10_000.0) as i32;
            }
        }
        "visibility" => {
            let lower = trimmed.to_ascii_lowercase();
            if lower == "hidden" || lower == "collapse" {
                ctx.visibility_hidden = true;
            } else if lower == "visible" {
                ctx.visibility_hidden = false;
            }
        }
        "margin" => apply_margin_shorthand(style, ctx, trimmed),
        "margin-top" => apply_margin_side(style, ctx, 0, trimmed),
        "margin-right" => apply_margin_side(style, ctx, 1, trimmed),
        "margin-bottom" => apply_margin_side(style, ctx, 2, trimmed),
        "margin-left" => apply_margin_side(style, ctx, 3, trimmed),
        "padding" => apply_padding_shorthand(style, ctx, trimmed),
        "padding-top" => apply_padding_side(style, ctx, 0, trimmed),
        "padding-right" => apply_padding_side(style, ctx, 1, trimmed),
        "padding-bottom" => apply_padding_side(style, ctx, 2, trimmed),
        "padding-left" => apply_padding_side(style, ctx, 3, trimmed),
        "border" => apply_border_side(style, ctx, None, trimmed),
        "border-top" => apply_border_side(style, ctx, Some(0), trimmed),
        "border-right" => apply_border_side(style, ctx, Some(1), trimmed),
        "border-bottom" => apply_border_side(style, ctx, Some(2), trimmed),
        "border-left" => apply_border_side(style, ctx, Some(3), trimmed),
        "border-width" => apply_border_width_shorthand(style, ctx, trimmed),
        "border-style" => apply_border_style_shorthand(style, trimmed),
        "border-color" => apply_border_color_shorthand(style, trimmed),
        "border-top-width" => {
            if let Some(w) = parse_border_width(trimmed, em, root, viewport) {
                style.border.top.width_pt = w;
            }
        }
        "border-right-width" => {
            if let Some(w) = parse_border_width(trimmed, em, root, viewport) {
                style.border.right.width_pt = w;
            }
        }
        "border-bottom-width" => {
            if let Some(w) = parse_border_width(trimmed, em, root, viewport) {
                style.border.bottom.width_pt = w;
            }
        }
        "border-left-width" => {
            if let Some(w) = parse_border_width(trimmed, em, root, viewport) {
                style.border.left.width_pt = w;
            }
        }
        "border-top-style" => {
            if let Some(s) = parse_border_style(trimmed) {
                style.border.top.style = s;
            }
        }
        "border-right-style" => {
            if let Some(s) = parse_border_style(trimmed) {
                style.border.right.style = s;
            }
        }
        "border-bottom-style" => {
            if let Some(s) = parse_border_style(trimmed) {
                style.border.bottom.style = s;
            }
        }
        "border-left-style" => {
            if let Some(s) = parse_border_style(trimmed) {
                style.border.left.style = s;
            }
        }
        "border-top-color" => {
            if let Some(c) = parse_color(trimmed) {
                style.border.top.color = Some(c);
            }
        }
        "border-right-color" => {
            if let Some(c) = parse_color(trimmed) {
                style.border.right.color = Some(c);
            }
        }
        "border-bottom-color" => {
            if let Some(c) = parse_color(trimmed) {
                style.border.bottom.color = Some(c);
            }
        }
        "border-left-color" => {
            if let Some(c) = parse_color(trimmed) {
                style.border.left.color = Some(c);
            }
        }
        "border-radius" => {
            let base = split_top_level(trimmed, '/').first().copied().unwrap_or(trimmed);
            let basis = viewport.map(|v| v.0).unwrap_or(420.0);
            if let Some(tok) = split_ws_top(base).first()
                && let Some(v) = parse_pt(tok, em, root, viewport, basis)
                && v.is_finite()
            {
                style.border_radius_pt = v.clamp(0.0, 288.0);
            }
        }
        "border-collapse" => {
            let lower = trimmed.to_ascii_lowercase();
            if lower == "collapse" {
                style.border_collapse = true;
            } else if lower == "separate" {
                style.border_collapse = false;
            }
        }
        "border-spacing" => {
            if let Some(tok) = split_ws_top(trimmed).first()
                && let Some(v) = parse_pt(tok, em, root, viewport, 0.0)
                && v.is_finite()
            {
                style.border_spacing_pt = v.clamp(0.0, 72.0);
            }
        }
        "font" => {
            if let Some(parsed) = parse_font_shorthand(trimmed, ctx.parent_fs, viewport) {
                style.font_style = parsed.style;
                style.font_weight = parsed.weight;
                style.small_caps = parsed.small_caps;
                style.font_size_pt = parsed.size_pt;
                style.line_height = parsed.line_height.map(|v| v.clamp(0.8, 4.0));
                style.is_monospace = parsed.families.iter().any(|f| f.eq_ignore_ascii_case("monospace"));
                style.font_families = parsed.families;
            }
        }
        _ => {}
    }
}

fn parse_dim(value: &str, em: f32, root: f32, viewport: Option<(f32, f32)>) -> Option<Dim> {
    match parse_len_value(value, em, root, viewport)? {
        LenVal::Pt(v) => Some(Dim::Pt(v.clamp(0.0, 20_000.0))),
        LenVal::Percent(p) => Some(Dim::Percent(p.clamp(0.0, 1000.0))),
    }
}

fn parse_offset(value: &str, em: f32, root: f32, viewport: Option<(f32, f32)>) -> Option<Dim> {
    if value.trim().eq_ignore_ascii_case("auto") {
        return None;
    }
    match parse_len_value(value, em, root, viewport)? {
        LenVal::Pt(v) => Some(Dim::Pt(v.clamp(-10_000.0, 10_000.0))),
        LenVal::Percent(p) => Some(Dim::Percent(p.clamp(-1000.0, 1000.0))),
    }
}

fn clamp_finite(value: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if value.is_finite() { value.clamp(lo, hi) } else { fallback.clamp(lo, hi) }
}

fn clamp_style(style: &mut ComputedStyle, parent_fs: f32) {
    style.font_size_pt = clamp_finite(style.font_size_pt, 4.0, 96.0, parent_fs);
    style.font_weight = style.font_weight.clamp(100, 900);
    if let Some(line_height) = style.line_height {
        style.line_height = if line_height.is_finite() {
            Some(line_height.clamp(0.8, 4.0))
        } else {
            None
        };
    }
    style.opacity = clamp_finite(style.opacity, 0.0, 1.0, 1.0);
    style.widows = style.widows.clamp(1, 8);
    style.orphans = style.orphans.clamp(1, 8);
    style.margin.top = clamp_finite(style.margin.top, -72.0, 288.0, 0.0);
    style.margin.right = clamp_finite(style.margin.right, -72.0, 288.0, 0.0);
    style.margin.bottom = clamp_finite(style.margin.bottom, -72.0, 288.0, 0.0);
    style.margin.left = clamp_finite(style.margin.left, -72.0, 288.0, 0.0);
    style.padding.top = clamp_finite(style.padding.top, 0.0, 288.0, 0.0);
    style.padding.right = clamp_finite(style.padding.right, 0.0, 288.0, 0.0);
    style.padding.bottom = clamp_finite(style.padding.bottom, 0.0, 288.0, 0.0);
    style.padding.left = clamp_finite(style.padding.left, 0.0, 288.0, 0.0);
    style.border.top.width_pt = clamp_finite(style.border.top.width_pt, 0.0, 24.0, 0.0);
    style.border.right.width_pt = clamp_finite(style.border.right.width_pt, 0.0, 24.0, 0.0);
    style.border.bottom.width_pt = clamp_finite(style.border.bottom.width_pt, 0.0, 24.0, 0.0);
    style.border.left.width_pt = clamp_finite(style.border.left.width_pt, 0.0, 24.0, 0.0);
    style.border_radius_pt = clamp_finite(style.border_radius_pt, 0.0, 288.0, 0.0);
    style.border_spacing_pt = clamp_finite(style.border_spacing_pt, 0.0, 72.0, 1.5);
    style.letter_spacing_pt = clamp_finite(style.letter_spacing_pt, -72.0, 72.0, 0.0);
    style.word_spacing_pt = clamp_finite(style.word_spacing_pt, -288.0, 288.0, 0.0);
    style.text_indent_pt = clamp_finite(style.text_indent_pt, -288.0, 288.0, 0.0);
}
