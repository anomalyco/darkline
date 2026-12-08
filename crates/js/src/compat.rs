//! Compatibility transforms for the PDF JavaScript a document carries.
//!
//! Real forms were written against an ES3-era engine with sloppy semantics, and Psychoscript is
//! deliberately strict: an assignment to a name it has never seen is a `ReferenceError`, `new`
//! on a primitive wrapper is not constructible, and a module rejects the HTML comment lines old
//! editors wrote. None of that is a language bug; it is a boundary between a strict modern engine
//! and twenty-five years of documents.
//!
//! Everything that bridges that boundary lives in this one file, so removing it is mechanical:
//! if the engine ever grows an opt-in sloppy mode (undeclared assignment that creates a document
//! global), `hoist_undeclared` becomes unnecessary and its only caller, [`prepare_script`], can
//! drop the three steps below. Nothing else in the crate depends on the transforms themselves;
//! the compiled document module never remembers that they ran.
//!
//! The three transforms, in the order they run:
//!
//! 1. **HTML comment lines.** Old generators wrapped a script's body in `<!--`/`-->` so a browser
//!    that did not know `<script>` would show it as a comment. Annex B treats them as line
//!    comments; a module parser does not. They are removed per line, before parsing.
//! 2. **Undeclared left-hand sides (G1).** `total = a + b;` with no `var` is the single most
//!    common breakage in tax and invoice forms. The parsed AST is walked once, with the same
//!    scope nesting a script has; every identifier that is written (assignment or `++`/`--`)
//!    and bound by no enclosing `var`/`let`/`const`/`function`/`class`/parameter/`catch`, and
//!    that is not one of the document's globals, is collected and declared once at the top:
//!    `var total, subtotal;`. The cost is paid at compile time, never per event.
//! 3. **Boxed primitives (G2).** `new String(v)`, `new Number(v)`, `new Boolean(v)` become the
//!    plain conversions. Only those three bare constructors are rewritten: a `new` on any other
//!    plain function is left alone, because silently turning it into a call would drop `this` and
//!    change what the script means.
//!
//! A source the parser rejects is returned with only the comment lines stripped: Psychoscript
//! then reports its own syntax diagnostic, pointing at the line it could not compile, instead of
//! this layer inventing a message.

use std::collections::BTreeSet;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty, BindingPattern,
    Expression, Function, Statement, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{SourceType, Span};

/// Prepare one script for the document module: comment lines gone, undeclared writes declared,
/// boxed primitives converted, the source otherwise byte for byte.
pub fn prepare_script(source: &str) -> String {
    let text = strip_html_comments(source);
    transform(&text).unwrap_or(text)
}

/// Remove `<!--` and `-->` comment lines (Annex B's HTML-like comments). A line is a comment when
/// its first non-space characters are either opener; the rest of the line goes with it. The
/// opener must start the line so a string that merely contains `<!--` is untouched.
pub fn strip_html_comments(source: &str) -> String {
    if !source.contains("<!--") && !source.contains("-->") {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let body = line.trim_start();
        if body.starts_with("<!--") || body.starts_with("-->") {
            // Keep the newline so line numbers in a diagnostic still match the document.
            if line.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Parse and transform; `None` when the parser rejects the source.
fn transform(source: &str) -> Option<String> {
    let allocator = Allocator::default();
    // PDF field scripts frequently use top-level `return;` (they run inside a handler function).
    let opts = ParseOptions {
        allow_return_outside_function: true,
        ..ParseOptions::default()
    };
    let parsed = Parser::new(&allocator, source, SourceType::script())
        .with_options(opts)
        .parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let mut scan = Scan::default();
    scan.visit_program(&parsed.program);

    let mut out = apply_edits(source, &scan.removals, &scan.wraps);
    if !scan.undeclared.is_empty() {
        let mut names = String::new();
        for (i, name) in scan.undeclared.iter().enumerate() {
            if i > 0 {
                names.push_str(", ");
            }
            names.push_str(name);
        }
        out = format!("var {names};\n{out}");
    }
    Some(out)
}

/// The span of the call a stripped `new String/Number/Boolean(...)` becomes, or `None` for any
/// other expression.
fn stripped_call_span(new_expr: &oxc_ast::ast::NewExpression<'_>) -> Option<Span> {
    match &new_expr.callee {
        Expression::Identifier(id)
            if matches!(id.name.as_str(), "String" | "Number" | "Boolean") =>
        {
            Some(Span::new(id.span.start, new_expr.span.end))
        }
        _ => None,
    }
}

/// Apply the `new ` removals and the parentheses that keep a nested `new` parseable, back to
/// front so earlier spans keep their offsets.
fn apply_edits(source: &str, removals: &[Span], wraps: &[Span]) -> String {
    if removals.is_empty() && wraps.is_empty() {
        return source.to_string();
    }
    let mut edits: Vec<(u32, u32, &str)> = Vec::with_capacity(removals.len() + wraps.len() * 2);
    for span in removals {
        edits.push((span.start, span.end, ""));
    }
    for span in wraps {
        edits.push((span.start, span.start, "("));
        edits.push((span.end, span.end, ")"));
    }
    edits.sort_by_key(|&(start, end, _)| (std::cmp::Reverse(start), std::cmp::Reverse(end)));
    let mut out = source.to_string();
    for (start, end, text) in edits {
        let start = start as usize;
        let end = (end as usize).min(out.len());
        if start <= end {
            out.replace_range(start..end, text);
        }
    }
    out
}

/// The names a document script can already see without declaring them: the prelude's objects,
/// the document/field API, and the engine's own globals. A write to one of these is a write to
/// the global, which Psychoscript would reject too, but hoisting it would shadow the real thing
/// with `undefined` — far worse than the error. The list is deliberately broad.
const KNOWN_GLOBALS: &[&str] = &[
    // The document model the prelude publishes.
    "doc",
    "app",
    "util",
    "color",
    "global",
    "event",
    "console",
    "this",
    "Doc",
    "Field",
    "Event",
    // Constants.
    "display",
    "border",
    "Border",
    "highlight",
    "position",
    "scaleHow",
    "scaleWhen",
    "style",
    "zoomtype",
    "font",
    "cursor",
    "trans",
    "ColorConvert",
    "ColorEqual",
    // Document methods, published as bare globals.
    "getField",
    "numFields",
    "getNthFieldName",
    "calculateNow",
    "resetForm",
    "printDoc",
    "gotoNamedDest",
    "getPrintParams",
    "syncAnnotScan",
    "addScript",
    "removeScript",
    "getPageBox",
    "getPageNumWords",
    "getPageNthWord",
    "getPageRotation",
    // The engine's standard globals.
    "undefined",
    "NaN",
    "Infinity",
    "globalThis",
    "Object",
    "Array",
    "String",
    "Number",
    "Boolean",
    "Symbol",
    "Math",
    "JSON",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "EvalError",
    "URIError",
    "AggregateError",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Promise",
    "Proxy",
    "Reflect",
    "ArrayBuffer",
    "DataView",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float32Array",
    "Float64Array",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "TextEncoder",
    "TextDecoder",
    "URL",
    "URLSearchParams",
    "Headers",
    "Buffer",
    "Iterator",
    "Function",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "escape",
    "unescape",
    "encodeURI",
    "decodeURI",
    "encodeURIComponent",
    "decodeURIComponent",
    "atob",
    "btoa",
    "structuredClone",
    "crypto",
];

fn is_known_global(name: &str) -> bool {
    name.starts_with("AF") || KNOWN_GLOBALS.contains(&name)
}

/// One scope's bindings.
#[derive(Default)]
struct Frame {
    names: Vec<String>,
}

#[derive(Default)]
struct Scan {
    frames: Vec<Frame>,
    /// Names written but bound nowhere: the `var` list to prepend.
    undeclared: BTreeSet<String>,
    /// `new ` prefixes to delete (from `new`'s start to the callee's start).
    removals: Vec<Span>,
    /// Stripped constructors that are an outer `new`'s direct callee, as the call span to
    /// parenthesise (`new new String(1)` -> `new (String(1))`).
    wraps: Vec<Span>,
}

impl Scan {
    fn push(&mut self, names: Vec<String>) {
        self.frames.push(Frame { names });
    }

    fn pop(&mut self) {
        self.frames.pop();
    }

    fn bound(&self, name: &str) -> bool {
        self.frames
            .iter()
            .any(|f| f.names.iter().any(|n| n == name))
    }

    fn write(&mut self, name: &str) {
        if !self.bound(name) && !is_known_global(name) {
            self.undeclared.insert(name.to_string());
        }
    }

    /// Every name an assignment target writes, including nested patterns, defaults and rests:
    /// `[a, {b: c = 1}, ...d] = v` writes a, c and d. A member target (`obj.x`, `arr[0]`) writes
    /// through an object, not a name, so it contributes nothing.
    fn write_assignment_target(&mut self, target: &AssignmentTarget<'_>) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(id) => self.write(&id.name),
            AssignmentTarget::ArrayAssignmentTarget(array) => {
                for element in array.elements.iter().flatten() {
                    self.write_assignment_target_maybe_default(element);
                }
                if let Some(rest) = &array.rest {
                    self.write_assignment_target(&rest.target);
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                for property in &object.properties {
                    match property {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(property) => {
                            self.write(&property.binding.name);
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(property) => {
                            self.write_assignment_target_maybe_default(&property.binding);
                        }
                    }
                }
                if let Some(rest) = &object.rest {
                    self.write_assignment_target(&rest.target);
                }
            }
            _ => {}
        }
    }

    fn write_assignment_target_maybe_default(&mut self, target: &AssignmentTargetMaybeDefault<'_>) {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
                self.write_assignment_target(&with_default.binding);
            }
            target => {
                if let Some(target) = target.as_assignment_target() {
                    self.write_assignment_target(target);
                }
            }
        }
    }

    fn frame_with(&mut self, names: Vec<String>, f: impl FnOnce(&mut Self)) {
        self.push(names);
        f(self);
        self.pop();
    }
}

/// Every binding a pattern introduces (`{a, b: [c, ...d]}`, `x = 1`).
fn pattern_names(pattern: &BindingPattern<'_>, out: &mut Vec<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => out.push(id.name.to_string()),
        BindingPattern::ObjectPattern(object) => {
            for property in &object.properties {
                pattern_names(&property.value, out);
            }
            if let Some(rest) = &object.rest {
                pattern_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(array) => {
            for element in array.elements.iter().flatten() {
                pattern_names(element, out);
            }
            if let Some(rest) = &array.rest {
                pattern_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(assign) => pattern_names(&assign.left, out),
    }
}

/// The `var` and function declarations of a function body — what hoists to its frame — without
/// entering a nested function or class.
fn function_vars(statements: &[Statement<'_>], out: &mut Vec<String>) {
    for statement in statements {
        match statement {
            Statement::VariableDeclaration(decl) if decl.kind == VariableDeclarationKind::Var => {
                for declarator in &decl.declarations {
                    pattern_names(&declarator.id, out);
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    out.push(id.name.to_string());
                }
            }
            Statement::BlockStatement(block) => function_vars(&block.body, out),
            Statement::IfStatement(stmt) => {
                function_vars(std::slice::from_ref(&stmt.consequent), out);
                if let Some(alternate) = &stmt.alternate {
                    function_vars(std::slice::from_ref(alternate), out);
                }
            }
            Statement::ForStatement(stmt) => {
                if let Some(init) = &stmt.init
                    && let oxc_ast::ast::ForStatementInit::VariableDeclaration(decl) = init
                    && decl.kind == VariableDeclarationKind::Var
                {
                    for declarator in &decl.declarations {
                        pattern_names(&declarator.id, out);
                    }
                }
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::ForInStatement(stmt) => {
                if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left
                    && decl.kind == VariableDeclarationKind::Var
                {
                    for declarator in &decl.declarations {
                        pattern_names(&declarator.id, out);
                    }
                }
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::ForOfStatement(stmt) => {
                if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left
                    && decl.kind == VariableDeclarationKind::Var
                {
                    for declarator in &decl.declarations {
                        pattern_names(&declarator.id, out);
                    }
                }
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::WhileStatement(stmt) => {
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::DoWhileStatement(stmt) => {
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::LabeledStatement(stmt) => {
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::WithStatement(stmt) => {
                function_vars(std::slice::from_ref(&stmt.body), out);
            }
            Statement::TryStatement(stmt) => {
                function_vars(&stmt.block.body, out);
                if let Some(handler) = &stmt.handler {
                    function_vars(&handler.body.body, out);
                }
                if let Some(finalizer) = &stmt.finalizer {
                    function_vars(&finalizer.body, out);
                }
            }
            Statement::SwitchStatement(stmt) => {
                for case in &stmt.cases {
                    function_vars(&case.consequent, out);
                }
            }
            _ => {}
        }
    }
}

/// Block-level declarations (`let`, `const`, `class`, and a function name), without descending.
fn lexical_names(statements: &[Statement<'_>], out: &mut Vec<String>) {
    for statement in statements {
        match statement {
            Statement::VariableDeclaration(decl) => {
                for declarator in &decl.declarations {
                    pattern_names(&declarator.id, out);
                }
            }
            Statement::FunctionDeclaration(func) => {
                if let Some(id) = &func.id {
                    out.push(id.name.to_string());
                }
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    out.push(id.name.to_string());
                }
            }
            _ => {}
        }
    }
}

impl<'a> Visit<'a> for Scan {
    fn visit_program(&mut self, program: &oxc_ast::ast::Program<'a>) {
        // Record top-level `var`, `let`, `const`, `function` and `class` bindings so a write to
        // a top-level `let x = 1; x = 2;` is never re-hoisted as `var x;` (which would collide).
        let mut names = Vec::new();
        function_vars(&program.body, &mut names);
        lexical_names(&program.body, &mut names);
        self.frame_with(names, |scan| walk::walk_program(scan, program));
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
        let mut names = Vec::new();
        for param in &func.params.items {
            pattern_names(&param.pattern, &mut names);
        }
        if let Some(rest) = &func.params.rest {
            pattern_names(&rest.rest.argument, &mut names);
        }
        if let Some(body) = &func.body {
            function_vars(&body.statements, &mut names);
        }
        self.frame_with(names, |scan| walk::walk_function(scan, func, flags));
    }

    fn visit_arrow_function_expression(
        &mut self,
        func: &oxc_ast::ast::ArrowFunctionExpression<'a>,
    ) {
        let mut names = Vec::new();
        for param in &func.params.items {
            pattern_names(&param.pattern, &mut names);
        }
        if let Some(rest) = &func.params.rest {
            pattern_names(&rest.rest.argument, &mut names);
        }
        if let oxc_ast::ast::ArrowFunctionBody::FunctionBody(body) = &func.body {
            function_vars(&body.statements, &mut names);
        }
        self.frame_with(names, |scan| {
            walk::walk_arrow_function_expression(scan, func)
        });
    }

    fn visit_block_statement(&mut self, block: &oxc_ast::ast::BlockStatement<'a>) {
        let mut names = Vec::new();
        lexical_names(&block.body, &mut names);
        self.frame_with(names, |scan| walk::walk_block_statement(scan, block));
    }

    fn visit_catch_clause(&mut self, clause: &oxc_ast::ast::CatchClause<'a>) {
        let mut names = Vec::new();
        if let Some(param) = &clause.param {
            pattern_names(&param.pattern, &mut names);
        }
        self.frame_with(names, |scan| walk::walk_catch_clause(scan, clause));
    }

    fn visit_for_statement(&mut self, stmt: &oxc_ast::ast::ForStatement<'a>) {
        let mut names = Vec::new();
        if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(decl)) = &stmt.init {
            for declarator in &decl.declarations {
                pattern_names(&declarator.id, &mut names);
            }
        }
        self.frame_with(names, |scan| walk::walk_for_statement(scan, stmt));
    }

    fn visit_for_in_statement(&mut self, stmt: &oxc_ast::ast::ForInStatement<'a>) {
        let mut names = Vec::new();
        if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left {
            for declarator in &decl.declarations {
                pattern_names(&declarator.id, &mut names);
            }
        } else if let Some(target) = stmt.left.as_assignment_target() {
            self.write_assignment_target(target);
        }
        self.frame_with(names, |scan| walk::walk_for_in_statement(scan, stmt));
    }

    fn visit_for_of_statement(&mut self, stmt: &oxc_ast::ast::ForOfStatement<'a>) {
        let mut names = Vec::new();
        if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left {
            for declarator in &decl.declarations {
                pattern_names(&declarator.id, &mut names);
            }
        } else if let Some(target) = stmt.left.as_assignment_target() {
            self.write_assignment_target(target);
        }
        self.frame_with(names, |scan| walk::walk_for_of_statement(scan, stmt));
    }

    fn visit_switch_statement(&mut self, stmt: &oxc_ast::ast::SwitchStatement<'a>) {
        let mut names = Vec::new();
        for case in &stmt.cases {
            lexical_names(&case.consequent, &mut names);
        }
        self.frame_with(names, |scan| walk::walk_switch_statement(scan, stmt));
    }

    fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
        let mut names = Vec::new();
        if let Some(id) = &class.id {
            names.push(id.name.to_string());
        }
        self.frame_with(names, |scan| walk::walk_class(scan, class));
    }

    fn visit_assignment_expression(&mut self, expr: &oxc_ast::ast::AssignmentExpression<'a>) {
        self.write_assignment_target(&expr.left);
        walk::walk_assignment_expression(self, expr);
    }

    fn visit_update_expression(&mut self, expr: &oxc_ast::ast::UpdateExpression<'a>) {
        if let oxc_ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = &expr.argument
        {
            self.write(&id.name);
        }
        walk::walk_update_expression(self, expr);
    }

    fn visit_new_expression(&mut self, expr: &oxc_ast::ast::NewExpression<'a>) {
        if let Some(call) = stripped_call_span(expr) {
            self.removals.push(Span::new(expr.span.start, call.start));
        } else if let Expression::NewExpression(inner) = &expr.callee
            && let Some(call) = stripped_call_span(inner)
        {
            // `new new String(1)` parses as `new (new String(1))`: deleting the inner `new `
            // would leave `new String(1)`, changing the tree and keeping a boxed constructor.
            // Parenthesise the call the inner constructor becomes, so the outer `new` still
            // receives exactly one argument and a second pass has nothing left to rewrite.
            self.wraps.push(call);
        }
        walk::walk_new_expression(self, expr);
    }
}
