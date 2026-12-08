//! Adversarial property and fuzz suites for the PDF JavaScript compatibility rewriter
//! (`reader-js::compat`).
//!
//! `prepare_script` sits between twenty-five years of sloppy form scripts and a strict engine:
//! it strips HTML comment lines, declares undeclared writes and turns boxed primitives into
//! conversions. Every string here is untrusted input from a PDF. None may panic, the transforms
//! must be idempotent, and a script the layer accepts must compile and run as a strict module
//! without a `ReferenceError`.
//!
//! The structured generator covers deep nesting, `for..in`/`for..of` with declared and
//! undeclared loop variables, top-level `return`, HTML comment lines in both line endings,
//! `new String`/`Number`/`Boolean` versus `new Date`/`RegExp`/`Array`/`Object`, shadowed
//! lexical bindings, known document globals and `AF*` identifiers, compound updates and
//! destructuring assignment.

use std::collections::BTreeSet;

use reader_js::compat::{prepare_script, strip_html_comments};
use tear_pbt::prelude::*;

// ---------------------------------------------------------------------------------------------
// Invariants
// ---------------------------------------------------------------------------------------------

fn assert_strip_invariants(source: &str) {
    let stripped = strip_html_comments(source);
    prop_assert!(
        stripped.len() <= source.len(),
        "strip_html_comments grew the source: {} -> {} bytes",
        source.len(),
        stripped.len()
    );
    prop_assert_eq!(
        strip_html_comments(&stripped),
        stripped,
        "strip_html_comments is not idempotent"
    );
    prop_assert_eq!(
        stripped.matches('\n').count(),
        source.matches('\n').count(),
        "strip_html_comments changed the line count"
    );
    for line in stripped.lines() {
        let body = line.trim_start();
        prop_assert!(
            !body.starts_with("<!--") && !body.starts_with("-->"),
            "an HTML comment line survived: {line:?}"
        );
    }
}

/// Idempotence on an arbitrary input. `prepare_script` first strips comment lines and then only
/// prepends declarations or deletes `new `; running it on its own output must change nothing.
fn assert_prepare_idempotent(source: &str) -> String {
    let once = prepare_script(source);
    let twice = prepare_script(&once);
    prop_assert_eq!(
        twice,
        once,
        "prepare_script is not idempotent; source: {source:?}"
    );
    once
}

/// The names in the `var a, b;` line `transform` prepends. Generated scripts begin with `0;` so
/// a leading `var` line can only be the hoist prefix (never an authored declaration).
fn hoisted_names(prepared: &str) -> BTreeSet<String> {
    let Some(first) = prepared.split('\n').next() else {
        return BTreeSet::new();
    };
    let Some(rest) = first.strip_prefix("var ") else {
        return BTreeSet::new();
    };
    let Some(names) = rest.strip_suffix(';') else {
        return BTreeSet::new();
    };
    if names.contains('=') {
        return BTreeSet::new();
    }
    names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn names(items: &[String]) -> BTreeSet<String> {
    items.iter().cloned().collect()
}

/// Compile and run `prepared` as a strict module, inside the handler function the document
/// bundle wraps each script in. Returns the module's value or the engine's diagnostic.
fn run_strict(prepared: &str) -> Result<serde_json::Value, String> {
    let module = format!("function __pbt(event) {{\n{prepared}\n}}\n__pbt({{}});");
    let runtime = reader_js::runtime();
    let mut session = runtime
        .live_session("0", &Default::default())
        .map_err(|diagnostic| diagnostic.message_lossy())?;
    let outcome = session.eval_module(&module, "pbt-script");
    outcome.json().map_err(|diagnostic| diagnostic.message_lossy())
}

fn compact(source: &str) -> String {
    source.chars().filter(|c| !c.is_whitespace()).collect()
}

// ---------------------------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------------------------

/// Arbitrary Unicode with control characters, supplementary scalars and quote/escape soup.
#[derive(Clone, Debug, Arbitrary)]
struct TextCase {
    #[arbitrary(with = tear_pbt::r#gen::string().max_len(120))]
    unicode: String,
    #[arbitrary(with = tear_pbt::r#gen::string_of(
        tear_pbt::r#gen::char_range('\u{0}'..='\u{1f}'),
        0..=20
    ))]
    controls: String,
    #[arbitrary(with = tear_pbt::r#gen::string_of(
        tear_pbt::r#gen::char_range('\u{10000}'..='\u{10fff}'),
        0..=20
    ))]
    supplementary: String,
}

impl TextCase {
    fn text(&self) -> String {
        format!(
            "{}<!-- {} -->{} `new String({:?})` return {}; \\'\\\"<!-- x -->",
            self.unicode, self.controls, self.supplementary, self.unicode, self.controls
        )
    }
}

/// One generated legacy script. Shape 7 (destructuring) has its own property so a missing hoist
/// there is reported on its own rather than mixed into every other shape.
#[derive(Clone, Debug, Arbitrary)]
struct JsPlan {
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=7))]
    shape: u8,
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=40))]
    depth: u8,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    crlf: bool,
    #[arbitrary(with = tear_pbt::r#gen::alphanumeric().min_len(1).max_len(6))]
    name: String,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    declared: bool,
}

impl JsPlan {
    fn label(&self) -> &'static str {
        match self.shape {
            0 => "nested-parens",
            1 => "nested-blocks",
            2 => "nested-functions",
            3 => "ternary-chain",
            4 => "for-in-of",
            5 => "top-level-return",
            6 => "boxed-primitives",
            _ => "shadowed-bindings",
        }
    }

    fn source(&self) -> (String, BTreeSet<String>) {
        // The underscore keeps generated identifiers out of the reserved-word set:
        // v + "ar" would otherwise be the reserved word var, which is not writable.
        let id = format!("v_{}", self.name);
        let depth = usize::from(self.depth);
        let (body, undeclared) = match self.shape {
            0 => {
                let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
                (format!("{id} = {expression};"), vec![id.clone()])
            }
            1 => (
                format!("{}{id} = 1;{}", "{".repeat(depth), "}".repeat(depth)),
                vec![id.clone()],
            ),
            2 => {
                let mut body = String::new();
                for level in 0..depth {
                    body.push_str(&format!("function f{level}() {{\n"));
                }
                body.push_str(&format!("{id} = 1;\n"));
                for _ in 0..depth {
                    body.push_str("}\n");
                }
                if depth > 0 {
                    body.push_str("f0();\n");
                }
                (body, vec![id.clone()])
            }
            3 => {
                let expression = format!("{}1{}", "true ? ".repeat(depth), " : 0".repeat(depth));
                (format!("{id} = {expression};"), vec![id.clone()])
            }
            4 => {
                let other = format!("w_{}", self.name);
                let body = format!(
                    "for ({id} in {{a: 1, b: 2}}) {{ {id} += 1; }}\n\
                     for ({other} of [1, 2, 3]) {{ {other} += 1; }}\n\
                     {id}++;\n\
                     {other}--;"
                );
                (body, vec![id.clone(), other])
            }
            5 => (format!("{id} = 1;\nreturn {id};"), vec![id.clone()]),
            6 => {
                let y = format!("y_{}", self.name);
                let z = format!("z_{}", self.name);
                let body = format!(
                    "{id} = new String(1);\n\
                     {y} = new Number(2);\n\
                     {z} = new Boolean(false);\n\
                     var d = new Date(0);\n\
                     var r = new RegExp(\"a\");\n\
                     var a = new Array(1);\n\
                     var o = new Object();\n\
                     var keep = [d, r, a, o].length;"
                );
                (body, vec![id, y, z])
            }
            _ => {
                let body = format!(
                    "let shadow = 1;\n\
                     {{ let shadow = 2; shadow = 3; }}\n\
                     function shadowFn(shadow) {{ shadow = 4; }}\n\
                     try {{ throw 1; }} catch (shadow) {{ shadow = 5; }}\n\
                     var vShadow = shadow;\n\
                     {id} = 6;"
                );
                (body, vec![id.clone()])
            }
        };

        let mut script = String::from("0;\n");
        if self.declared {
            let declarations: Vec<&str> = undeclared.iter().map(String::as_str).collect();
            script.push_str(&format!("var {};\n", declarations.join(", ")));
        }
        script.push_str("<!-- legacy wrapper\n");
        for line in body.lines() {
            script.push_str("  ");
            script.push_str(line);
            script.push('\n');
        }
        script.push_str("-->\n");
        if self.crlf {
            script = script.replace('\n', "\r\n");
        }
        let expected = if self.declared { BTreeSet::new() } else { names(&undeclared) };
        (script, expected)
    }
}

/// Destructuring assignment to undeclared names: the G1 transform's hardest left-hand side.
#[derive(Clone, Debug, Arbitrary)]
struct DestructureCase {
    #[arbitrary(with = tear_pbt::r#gen::u8_range(1..=4))]
    count: u8,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    declared: bool,
    #[arbitrary(with = tear_pbt::r#gen::alphanumeric().min_len(1).max_len(6))]
    name: String,
}

impl DestructureCase {
    fn source(&self) -> (String, BTreeSet<String>) {
        let count = usize::from(self.count);
        let array: Vec<String> =
            (0..count).map(|i| format!("a_{}x{}", self.name, i)).collect();
        let object: Vec<String> =
            (0..count).map(|i| format!("o_{}x{}", self.name, i)).collect();
        let values: Vec<String> = (0..count).map(|i| (i + 1).to_string()).collect();
        let object_values: Vec<String> =
            object.iter().map(|name| format!("{name}: 1")).collect();
        let for_names: Vec<String> =
            (0..count).map(|i| format!("f_{}x{}", self.name, i)).collect();
        let mut script = String::from("0;\n");
        if self.declared {
            let mut all = array.clone();
            all.extend(object.clone());
            all.extend(for_names.clone());
            script.push_str(&format!("var {};\n", all.join(", ")));
        }
        script.push_str(&format!(
            "[{}] = [{}];\n({{ {} }} = {{ {} }});\nfor ([{}] of [[{}]]) {{ }}\n",
            array.join(", "),
            values.join(", "),
            object.iter().map(|name| format!("{name}: {name}")).collect::<Vec<_>>().join(", "),
            object_values.join(", "),
            for_names.join(", "),
            for_names.iter().map(|_| "1").collect::<Vec<_>>().join(", ")
        ));
        let mut undeclared = array;
        undeclared.extend(object);
        undeclared.extend(for_names);
        let expected = if self.declared { BTreeSet::new() } else { names(&undeclared) };
        (script, expected)
    }
}

/// A legacy field script that must run: undeclared writes and loop variables, HTML comments,
/// boxed primitives, a real `for..in` and `for..of`, and constructors that must keep `new`.
#[derive(Clone, Debug, Arbitrary)]
struct LegacyCase {
    #[arbitrary(with = tear_pbt::r#gen::i16_range(-1000..=1000))]
    a: i16,
    #[arbitrary(with = tear_pbt::r#gen::i16_range(-1000..=1000))]
    b: i16,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    crlf: bool,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    boxed: bool,
}

impl LegacyCase {
    fn expected(&self) -> i64 {
        i64::from(self.a) + i64::from(self.b) + 16
    }

    fn source(&self) -> String {
        let string = if self.boxed { "new String(\"ab\")" } else { "String(\"ab\")" };
        let number = if self.boxed { "new Number(4)" } else { "Number(4)" };
        let boolean = if self.boxed { "new Boolean(false)" } else { "Boolean(false)" };
        let mut script = format!(
            "<!-- legacy field script\n\
             total = {};\n\
             total += {};\n\
             var s = {string};\n\
             var n = {number};\n\
             var bo = {boolean};\n\
             for (k in {{x: 1, y: 2}}) {{ total += 1; }}\n\
             for (m of [1, 2, 3]) {{ total += m; }}\n\
             var d = new Date(0);\n\
             var r = new RegExp(\"a\");\n\
             var arr = new Array(1);\n\
             return total + s.length + n + (bo ? 100 : 0) + d.getTime() * 0 + r.source.length + arr.length;\n\
             -->\n",
            self.a, self.b
        );
        if self.crlf {
            script = script.replace('\n', "\r\n");
        }
        script
    }
}

/// A small nesting depth; the property maps it into 2..=5 so shrinking reaches the minimal
/// two-`new` counterexample.
#[derive(Clone, Debug, Arbitrary)]
struct DepthCase {
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=3))]
    depth: u8,
}

// ---------------------------------------------------------------------------------------------
// Properties: arbitrary text
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test]
fn prop_arbitrary_unicode_never_panics(cx: &mut PropCx, source: String) {
    cx.collect("unicode");
    cx.target(source.len() as f64, "bytes");
    assert_strip_invariants(&source);
    let _ = assert_prepare_idempotent(&source);
}

#[tear_pbt::test]
fn prop_pathological_text_never_panics(cx: &mut PropCx, case: TextCase) {
    let source = case.text();
    cx.collect("pathological");
    cx.target(source.chars().count() as f64, "chars");
    assert_strip_invariants(&source);
    let _ = assert_prepare_idempotent(&source);
}

// ---------------------------------------------------------------------------------------------
// Properties: generated scripts
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test]
fn prop_structured_scripts_hoist_exactly_their_undeclared_writes(cx: &mut PropCx, plan: JsPlan) {
    let (source, expected) = plan.source();
    cx.collect(plan.label());
    cx.collect(if plan.declared { "declared" } else { "undeclared" });
    cx.target(source.len() as f64, "script_bytes");
    assert_strip_invariants(&source);
    let prepared = assert_prepare_idempotent(&source);

    let hoisted = hoisted_names(&prepared);
    prop_assert_eq!(
        hoisted,
        expected,
        "the top-level var list is wrong; source: {source:?} prepared: {prepared:?}"
    );
    for forbidden in ["event", "app", "doc", "AFNumber_Format", "AFPercent_Format", "this"] {
        prop_assert!(
            !hoisted.contains(forbidden),
            "{forbidden} must never be hoisted; prepared: {prepared:?}"
        );
    }
}

#[tear_pbt::test]
fn prop_truncated_scripts_never_panic(cx: &mut PropCx, plan: JsPlan, cut: u8) {
    let (source, _) = plan.source();
    let mut end = source.len() * usize::from(cut) / 256;
    end = end.min(source.len());
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let broken = &source[..end];
    cx.collect(plan.label());
    cx.target(end as f64, "cut_bytes");
    assert_strip_invariants(broken);
    let once = prepare_script(broken);
    let twice = prepare_script(&once);
    prop_assert_eq!(
        twice,
        once,
        "prepare_script is not idempotent on truncated JavaScript; input: {broken:?}"
    );
}

#[tear_pbt::test]
fn prop_known_globals_and_lexical_bindings_are_never_hoisted(cx: &mut PropCx, tag: u8) {
    let source = String::from(
        "0;\n\
         event = 1;\n\
         app = 2;\n\
         doc = 3;\n\
         this.dummy = 4;\n\
         AFNumber_Format = 5;\n\
         AFPercent_Format = 6;\n\
         let lex = 7;\n\
         lex = 8;\n\
         const klex = 9;\n\
         var vlex = 10;\n\
         vlex = 11;\n\
         try { throw 1; } catch (cat) { cat = 12; }\n\
         function fn(param) { param = 13; fn = 14; }\n\
         { let block = 15; block = 16; }\n\
         realUndeclared = 17;\n"
    );
    cx.collect("known-globals");
    cx.target(f64::from(tag), "tag");
    let prepared = assert_prepare_idempotent(&source);
    let hoisted = hoisted_names(&prepared);
    prop_assert_eq!(
        hoisted,
        names(&["realUndeclared".to_owned()]),
        "only the genuinely undeclared name may be hoisted; prepared: {prepared:?}"
    );
}

#[tear_pbt::test]
fn prop_boxed_primitives_become_conversions_and_others_keep_new(cx: &mut PropCx, gap: u8) {
    // Always at least one space: `newString` would be one identifier, not a constructor.
    let separator = " ".repeat(usize::from(gap % 4) + 1);
    let source = format!(
        "0;\n\
         var s = new{separator}String(1);\n\
         var n = new{separator}Number(2);\n\
         var b = new{separator}Boolean(false);\n\
         var d = new{separator}Date(0);\n\
         var r = new{separator}RegExp(\"a\");\n\
         var a = new{separator}Array(1);\n\
         var o = new{separator}Object();\n"
    );
    cx.collect("boxed");
    let prepared = assert_prepare_idempotent(&source);
    let flat = compact(&prepared);
    for removed in ["newString", "newNumber", "newBoolean"] {
        prop_assert!(
            !flat.contains(removed),
            "{removed} survived; prepared: {prepared:?}"
        );
    }
    for kept in ["newDate", "newRegExp", "newArray", "newObject"] {
        prop_assert!(
            flat.contains(kept),
            "{kept} was rewritten away; prepared: {prepared:?}"
        );
    }
}

#[tear_pbt::test(seed = 1)]
fn prop_prepare_script_is_idempotent_on_parseable_nested_new(cx: &mut PropCx, case: DepthCase) {
    let depth = usize::from(case.depth) + 2;
    let source = format!("{}String(1);", "new ".repeat(depth));
    cx.collect("nested-new");
    let once = prepare_script(&source);
    let twice = prepare_script(&once);
    let run = run_strict(&once);
    prop_assert_eq!(
        twice,
        once,
        "prepare_script is not idempotent on parseable JavaScript (one pass leaves a boxed constructor the engine rejects); source: {source:?} once: {once:?} strict run of one pass: {run:?}"
    );
}

#[tear_pbt::test(seed = 1)]
fn prop_destructuring_writes_are_hoisted_and_run(cx: &mut PropCx, case: DestructureCase) {
    let (source, expected) = case.source();
    cx.collect(if case.declared { "declared" } else { "undeclared" });
    let prepared = assert_prepare_idempotent(&source);
    let hoisted = hoisted_names(&prepared);
    let run = run_strict(&prepared);
    prop_assert_eq!(
        hoisted,
        expected,
        "undeclared destructuring targets were not hoisted; source: {source:?} prepared: {prepared:?} strict run: {run:?}"
    );
    let value = match run {
        Ok(value) => value,
        Err(error) => {
            prop_assert!(
                false,
                "prepared destructuring script failed in strict mode: {error}; prepared: {prepared:?}"
            );
            return;
        }
    };
    prop_assert!(value.is_object() || value.is_null(), "unexpected value {value}");
}

// ---------------------------------------------------------------------------------------------
// Properties: the rewritten script runs in the strict engine
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test]
fn prop_valid_legacy_script_runs_cleanly_in_strict_mode(cx: &mut PropCx, case: LegacyCase) {
    let source = case.source();
    cx.collect(if case.boxed { "boxed" } else { "plain" });
    cx.collect(if case.crlf { "crlf" } else { "lf" });
    let prepared = assert_prepare_idempotent(&source);
    prop_assert!(!prepared.contains("<!--"), "comment opener survived: {prepared:?}");
    prop_assert!(!compact(&prepared).contains("newString"), "boxed String survived");
    let value = match run_strict(&prepared) {
        Ok(value) => value,
        Err(error) => {
            prop_assert!(false, "strict module failed: {error}; prepared: {prepared:?}");
            return;
        }
    };
    prop_assert_eq!(
        value,
        serde_json::json!(case.expected()),
        "the rewritten script computed a different value; source: {source:?} prepared: {prepared:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Shrinking proof
// ---------------------------------------------------------------------------------------------

#[test]
fn pbt_shrinks_a_planted_script_failure_and_emits_a_replay_token() {
    let result = property(
        r#gen::string_of(r#gen::char_range('a'..='f'), 0..=24),
        |cx, script: String| {
            cx.target(script.len() as f64, "len");
            assert!(
                !script.contains('e'),
                "planted failure: generated script contains an e"
            );
        },
    )
    .seed(1)
    .runs(200)
    .failure_dir("none")
    .run();
    let report = result.expect_err("the planted failure must be found");
    let token = report
        .token
        .as_deref()
        .expect("a failure report carries a replay token");
    assert!(token.starts_with("tpbt1_"), "unexpected token: {token}");
    assert_eq!(
        report.minimal_counterexample.as_deref(),
        Some("\"e\""),
        "the shrinker must reduce the script to the single offending character"
    );
    assert!(
        report.initial_atoms > report.minimal_atoms,
        "the counterexample was not shrunk: {} -> {}",
        report.initial_atoms,
        report.minimal_atoms
    );
    println!(
        "shrunk {} -> {} atoms, replay token {token}",
        report.initial_atoms, report.minimal_atoms
    );
}