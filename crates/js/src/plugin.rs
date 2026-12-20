//! A small, positive-allowlist JavaScript reducer for local plugins.
//!
//! Plugins are not document scripts: they get one read-only `event` value, return JSON data and
//! nothing else. The source is bounded and scanned for nesting before OXC sees it; OXC's AST is
//! then checked against a strict allowlist before the pinned Psychoscript compiler may run a
//! single byte. Anything not explicitly listed here is rejected.

use std::collections::BTreeSet;
use std::panic::AssertUnwindSafe;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrayExpression, BinaryExpression, BindingPattern, Expression, ObjectExpression, ObjectPropertyKind,
    Program as AstProgram, PropertyKey, PropertyKind, Statement, UnaryExpression, VariableDeclaration,
    VariableDeclarationKind,
};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;
use oxc_syntax::operator::{BinaryOperator, LogicalOperator, UnaryOperator};
use psychoscript::{
    Clock, Compiled, Diagnostic, DiagnosticKind, DisabledClock, DisabledRandom, Limits, ProgramOptions, Runtime,
};

/// The most source bytes a plugin program may have.
pub const MAX_SOURCE_BYTES: usize = 8 * 1024;
/// The most lexical tokens the pre-scan accepts before OXC parses anything.
const MAX_TOKENS: usize = 1024;
/// Bracket and prefix-operator nesting accepted before OXC parses anything.
const MAX_NESTING: usize = 32;
/// AST nodes accepted after parsing.
const MAX_AST_NODES: usize = 1024;
/// AST recursion depth accepted by the validator.
const MAX_AST_DEPTH: usize = 32;
/// Simple locals one program may declare.
const MAX_LOCALS: usize = 48;
/// Elements in one array or object literal.
const MAX_COLLECTION_ITEMS: usize = 32;
/// Maximum static and computed member chain length.
const MAX_MEMBER_CHAIN: usize = 8;
/// Maximum numeric array index accepted in computed member access.
const MAX_ARRAY_INDEX: u64 = 1024;
/// Static cost of reading a whole context sample; subpaths cost like event leaf fields.
const CONTEXT_COST: u64 = 64;
/// Statements in the program or one block.
const MAX_STATEMENTS: usize = 64;
/// Declarators in one `const`/`let` statement.
const MAX_DECLARATORS: usize = 16;
/// Static expansion budget for returned values, covering shared-reference DAGs and string growth.
const MAX_RESULT_UNITS: u64 = 8 * 1024;

const PLUGIN_TIMEOUT_MS: u64 = 25;
const PLUGIN_SLICE_MS: u64 = 25;
const PLUGIN_MAX_STEPS: u64 = 100_000;
const PLUGIN_HEAP_BYTES: u64 = 2 * 1024 * 1024;
const PLUGIN_OUTPUT_BYTES: usize = 32 * 1024;
const PLUGIN_VALUE_DEPTH: usize = 16;
const PLUGIN_COMPILE_STACK_BYTES: usize = 512 * 1024;

/// Why a plugin program could not be compiled or run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A budget or resource limit was reached.
    Limit,
    /// The source is unsupported, malformed or failed while running.
    Script,
}

/// A compiled plugin reducer. It is compiled once and run with a fresh VM per event.
#[derive(Clone)]
pub struct Program {
    runtime: Runtime,
    compiled: Compiled,
}

impl Program {
    /// Validate and compile `source`, rejecting anything outside the positive allowlist.
    pub fn compile(source: &str) -> Result<Self, Failure> {
        validate_source(source)?;
        let runtime = plugin_runtime();
        let compiled = runtime.compile(source).map_err(|_| Failure::Script)?;
        Ok(Self { runtime, compiled })
    }

    /// Run the compiled reducer once with a read-only `event` binding.
    pub fn run(&self, event: serde_json::Value) -> Result<serde_json::Value, Failure> {
        let options = ProgramOptions::new().bindings([("event", event)]).run_id("plugin");
        let outcome = self.runtime.execute_with(&self.compiled, &options);
        if outcome.truncated {
            return Err(Failure::Limit);
        }
        let data = outcome.result.map_err(map_diagnostic)?;
        Ok(data.to_json())
    }
}

fn plugin_limits() -> Limits {
    Limits {
        timeout_ms: Some(PLUGIN_TIMEOUT_MS),
        max_output_bytes: Some(PLUGIN_OUTPUT_BYTES),
        max_heap_bytes: Some(PLUGIN_HEAP_BYTES),
        max_value_depth: Some(PLUGIN_VALUE_DEPTH),
        max_source_bytes: Some(MAX_SOURCE_BYTES),
        clock: Clock::Wall,
        slice_ms: Some(PLUGIN_SLICE_MS),
        max_steps: Some(PLUGIN_MAX_STEPS),
    }
}

fn plugin_runtime() -> Runtime {
    Runtime::make()
        .offload(false)
        .limits(plugin_limits())
        .clock(DisabledClock::new("clock is unavailable to plugins"))
        .random(DisabledRandom::new("randomness is unavailable to plugins"))
        .compile_stack_bytes(PLUGIN_COMPILE_STACK_BYTES)
}

fn map_diagnostic(diagnostic: Diagnostic) -> Failure {
    match diagnostic.kind {
        DiagnosticKind::TimeoutExceeded
        | DiagnosticKind::SliceExceeded
        | DiagnosticKind::MemoryLimitExceeded
        | DiagnosticKind::Truncated
        | DiagnosticKind::StepExceeded => Failure::Limit,
        _ => Failure::Script,
    }
}

fn validate_source(source: &str) -> Result<(), Failure> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Failure::Limit);
    }
    if source.trim().is_empty() {
        return Err(Failure::Script);
    }
    pre_scan(source)?;

    let allocator = Allocator::default();
    let options = ParseOptions {
        allow_return_outside_function: true,
        preserve_parens: false,
        ..ParseOptions::default()
    };
    let parsed = std::panic::catch_unwind(AssertUnwindSafe(|| {
        Parser::new(&allocator, source, SourceType::script())
            .with_options(options)
            .parse()
    }))
    .map_err(|_| Failure::Script)?;
    if !parsed.diagnostics.is_empty() {
        return Err(Failure::Script);
    }

    let mut validator = Validator::new();
    validator.program(&parsed.program)
}

// Before the recursive parser, count not only brackets but also the right-associative
// constructs that can nest without any brackets. V1 excludes templates, regular expressions,
// comments and escaped identifiers, so no quote/comment mismatch can hide a nesting run.
fn pre_scan(source: &str) -> Result<(), Failure> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut brackets = Vec::new();
    let mut recursive = 0;
    let mut tokens = 0;
    while let Some(&byte) = bytes.get(i) {
        i += 1;
        if byte.is_ascii_whitespace() {
            continue;
        }
        tokens += 1;
        if tokens > MAX_TOKENS {
            return Err(Failure::Limit);
        }
        let tail = &bytes[i - 1..];
        if tail.starts_with(b"===") || tail.starts_with(b"!==") {
            i += 2;
            continue;
        }
        if matches!(
            tail,
            [b'=' | b'!' | b'<' | b'>', b'=', ..] | [b'?', b'?', ..] | [b'&', b'&', ..] | [b'|', b'|', ..]
        ) {
            i += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => loop {
                let c = *bytes.get(i).ok_or(Failure::Script)?;
                i += 1;
                if c == byte {
                    break;
                }
                if c == b'\\' {
                    let escaped = *bytes.get(i).ok_or(Failure::Script)?;
                    if !matches!(escaped, b'\\' | b'\'' | b'"') {
                        return Err(Failure::Script);
                    }
                    i += 1;
                }
                if c == b'\r' || c == b'\n' {
                    return Err(Failure::Script);
                }
            },
            b'(' | b'[' | b'{' => brackets.push(byte),
            b')' | b']' | b'}' => {
                if !matches!(
                    (brackets.pop(), byte),
                    (Some(b'('), b')') | (Some(b'['), b']') | (Some(b'{'), b'}')
                ) {
                    return Err(Failure::Script);
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'$' => {
                let start = i - 1;
                while bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
                {
                    i += 1;
                }
                match &source[start..i] {
                    "if" | "while" | "new" | "else" | "do" | "for" | "with" => recursive += 1,
                    "typeof" | "delete" | "void" | "await" | "yield" | "async" | "function" | "class" | "export"
                    | "import" | "extends" | "in" | "instanceof" => return Err(Failure::Script),
                    _ => {}
                }
            }
            b'=' | b'!' | b'+' | b'-' | b'?' | b'*' => recursive += 1,
            b';' => recursive = 0,
            b'.' | b':' | b',' | b'%' | b'|' | b'&' | b'<' | b'>' => {}
            _ => return Err(Failure::Script),
        }
        if brackets.len() > MAX_NESTING || recursive > 64 {
            return Err(Failure::Limit);
        }
    }
    if !brackets.is_empty() {
        return Err(Failure::Script);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Number,
    Text,
    Array,
    EmptyObject,
    Context,
    ContextQuery,
    ContextTable,
    Other,
}

#[derive(Clone, Copy)]
enum Step<'a> {
    Key(&'a str),
    Index,
}

struct Binding {
    name: String,
    cost: u64,
    kind: Kind,
}

struct Validator {
    scopes: Vec<Vec<Binding>>,
    nodes: usize,
    locals: usize,
}

impl Validator {
    fn new() -> Self {
        Self {
            scopes: vec![Vec::new()],
            nodes: 0,
            locals: 0,
        }
    }

    fn bump(&mut self) -> Result<(), Failure> {
        self.nodes = self.nodes.checked_add(1).ok_or(Failure::Limit)?;
        if self.nodes > MAX_AST_NODES {
            Err(Failure::Limit)
        } else {
            Ok(())
        }
    }

    fn lookup(&self, name: &str) -> Option<(&Binding, Kind)> {
        for scope in self.scopes.iter().rev() {
            for bound in scope.iter().rev() {
                if bound.name == name {
                    return Some((bound, bound.kind));
                }
            }
        }
        None
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare(&mut self, name: &str, cost: u64, kind: Kind) -> Result<(), Failure> {
        if name.is_empty() || name == "event" || self.lookup(name).is_some() {
            return Err(Failure::Script);
        }
        if cost > MAX_RESULT_UNITS {
            return Err(Failure::Limit);
        }
        self.locals = self.locals.checked_add(1).ok_or(Failure::Limit)?;
        if self.locals > MAX_LOCALS {
            return Err(Failure::Limit);
        }
        let Some(scope) = self.scopes.last_mut() else {
            return Err(Failure::Script);
        };
        scope.push(Binding {
            name: name.to_owned(),
            cost,
            kind,
        });
        Ok(())
    }

    fn program(&mut self, program: &AstProgram<'_>) -> Result<(), Failure> {
        if program.hashbang.is_some() || !program.directives.is_empty() || program.body.is_empty() {
            return Err(Failure::Script);
        }
        if program.body.len() > MAX_STATEMENTS {
            return Err(Failure::Limit);
        }
        for statement in &program.body {
            self.statement(statement, 1)?;
        }
        if self.scopes.len() != 1 {
            return Err(Failure::Script);
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Statement<'_>, depth: usize) -> Result<(), Failure> {
        if depth > MAX_AST_DEPTH {
            return Err(Failure::Limit);
        }
        self.bump()?;
        match statement {
            Statement::EmptyStatement(_) => Ok(()),
            Statement::ExpressionStatement(expr) => self.expression(&expr.expression, depth + 1).map(|_| ()),
            Statement::BlockStatement(block) => {
                if block.body.len() > MAX_STATEMENTS {
                    return Err(Failure::Limit);
                }
                self.push_scope();
                let mut result = Ok(());
                for child in &block.body {
                    if let Err(error) = self.statement(child, depth + 1) {
                        result = Err(error);
                        break;
                    }
                }
                self.pop_scope();
                result
            }
            Statement::IfStatement(if_statement) => {
                let _ = self.expression(&if_statement.test, depth + 1)?;
                self.statement(&if_statement.consequent, depth + 1)?;
                if let Some(alternate) = &if_statement.alternate {
                    self.statement(alternate, depth + 1)?;
                }
                Ok(())
            }
            Statement::WhileStatement(while_statement) => {
                let _ = self.expression(&while_statement.test, depth + 1)?;
                self.statement(&while_statement.body, depth + 1)
            }
            Statement::ReturnStatement(return_statement) => {
                let argument = return_statement.argument.as_ref().ok_or(Failure::Script)?;
                let _ = self.expression(argument, depth + 1)?;
                Ok(())
            }
            Statement::VariableDeclaration(declaration) => self.variable_declaration(declaration, depth + 1),
            _ => Err(Failure::Script),
        }
    }

    fn variable_declaration(&mut self, declaration: &VariableDeclaration<'_>, depth: usize) -> Result<(), Failure> {
        if declaration.declare {
            return Err(Failure::Script);
        }
        if !matches!(
            declaration.kind,
            VariableDeclarationKind::Let | VariableDeclarationKind::Const
        ) {
            return Err(Failure::Script);
        }
        if declaration.declarations.is_empty() || declaration.declarations.len() > MAX_DECLARATORS {
            return Err(Failure::Limit);
        }
        for declarator in &declaration.declarations {
            let BindingPattern::BindingIdentifier(identifier) = &declarator.id else {
                return Err(Failure::Script);
            };
            let init = declarator.init.as_ref().ok_or(Failure::Script)?;
            let name = identifier.name.as_str();
            if name == "event" {
                return Err(Failure::Script);
            }
            let (cost, kind) = self.expression(init, depth + 1)?;
            self.declare(name, cost, kind)?;
        }
        Ok(())
    }

    fn expression(&mut self, expression: &Expression<'_>, depth: usize) -> Result<(u64, Kind), Failure> {
        if depth > MAX_AST_DEPTH {
            return Err(Failure::Limit);
        }
        self.bump()?;
        match expression {
            Expression::BooleanLiteral(_) | Expression::NullLiteral(_) => Ok((1, Kind::Other)),
            Expression::NumericLiteral(literal) => {
                if !literal.value.is_finite() {
                    return Err(Failure::Script);
                }
                Ok((1, Kind::Number))
            }
            Expression::StringLiteral(literal) => {
                if literal.value.as_str().is_none() {
                    return Err(Failure::Script);
                }
                let size = u64::from(literal.span.end.saturating_sub(literal.span.start)).max(1);
                if size > MAX_RESULT_UNITS {
                    Err(Failure::Limit)
                } else {
                    Ok((size, Kind::Text))
                }
            }
            Expression::Identifier(identifier) => {
                let name = identifier.name.as_str();
                if name == "event" {
                    return Err(Failure::Script);
                }
                let (binding, kind) = self.lookup(name).ok_or(Failure::Script)?;
                Ok((binding.cost, kind))
            }
            Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => {
                self.member(expression, depth)
            }
            Expression::ObjectExpression(object) => self.object(object, depth + 1).map(|cost| {
                let kind = if object.properties.is_empty() { Kind::EmptyObject } else { Kind::Other };
                (cost, kind)
            }),
            Expression::ArrayExpression(array) => self.array(array, depth + 1).map(|cost| (cost, Kind::Array)),
            Expression::BinaryExpression(binary) => self.binary(binary, depth),
            Expression::LogicalExpression(logical) => {
                if !matches!(
                    logical.operator,
                    LogicalOperator::Or | LogicalOperator::And | LogicalOperator::Coalesce
                ) {
                    return Err(Failure::Script);
                }
                let (left, left_kind) = self.expression(&logical.left, depth + 1)?;
                let (right, right_kind) = self.expression(&logical.right, depth + 1)?;
                let kind = joined_kind(left_kind, right_kind);
                let cost = if kind == Kind::Number { 32 } else { left.max(right) };
                Ok((cost, kind))
            }
            Expression::ConditionalExpression(conditional) => {
                let _ = self.expression(&conditional.test, depth + 1)?;
                let (consequent, consequent_kind) = self.expression(&conditional.consequent, depth + 1)?;
                let (alternate, alternate_kind) = self.expression(&conditional.alternate, depth + 1)?;
                let kind = joined_kind(consequent_kind, alternate_kind);
                let cost = if kind == Kind::Number {
                    32
                } else {
                    consequent.max(alternate)
                };
                Ok((cost, kind))
            }
            Expression::UnaryExpression(unary) => self.unary(unary, depth),
            Expression::CallExpression(call) => {
                if is_array_callee(&call.callee) {
                    Err(Failure::Limit)
                } else {
                    Err(Failure::Script)
                }
            }
            Expression::NewExpression(new) => {
                if is_array_callee(&new.callee) {
                    Err(Failure::Limit)
                } else {
                    Err(Failure::Script)
                }
            }
            _ => Err(Failure::Script),
        }
    }

    fn binary(&mut self, binary: &BinaryExpression<'_>, depth: usize) -> Result<(u64, Kind), Failure> {
        if !matches!(
            binary.operator,
            BinaryOperator::Equality
                | BinaryOperator::Inequality
                | BinaryOperator::StrictEquality
                | BinaryOperator::StrictInequality
                | BinaryOperator::LessThan
                | BinaryOperator::LessEqualThan
                | BinaryOperator::GreaterThan
                | BinaryOperator::GreaterEqualThan
                | BinaryOperator::Addition
                | BinaryOperator::Subtraction
                | BinaryOperator::Multiplication
                | BinaryOperator::Remainder
        ) {
            return Err(Failure::Script);
        }
        let (left, left_kind) = self.expression(&binary.left, depth + 1)?;
        let (right, right_kind) = self.expression(&binary.right, depth + 1)?;
        let kind = match binary.operator {
            BinaryOperator::Addition => {
                if left_kind == Kind::Number && right_kind == Kind::Number {
                    Kind::Number
                } else if left_kind == Kind::Text || right_kind == Kind::Text {
                    Kind::Text
                } else {
                    Kind::Other
                }
            }
            BinaryOperator::Subtraction | BinaryOperator::Multiplication | BinaryOperator::Remainder => {
                if left_kind == Kind::Number && right_kind == Kind::Number {
                    Kind::Number
                } else {
                    Kind::Other
                }
            }
            _ => Kind::Other,
        };
        let compare = matches!(
            binary.operator,
            BinaryOperator::Equality
                | BinaryOperator::Inequality
                | BinaryOperator::StrictEquality
                | BinaryOperator::StrictInequality
                | BinaryOperator::LessThan
                | BinaryOperator::LessEqualThan
                | BinaryOperator::GreaterThan
                | BinaryOperator::GreaterEqualThan
        );
        let cost = if compare || kind == Kind::Number {
            32
        } else {
            add_cost(left, right)?
        };
        Ok((cost, kind))
    }

    fn unary(&mut self, unary: &UnaryExpression<'_>, depth: usize) -> Result<(u64, Kind), Failure> {
        if !matches!(
            unary.operator,
            UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::LogicalNot
        ) {
            return Err(Failure::Script);
        }
        let _ = self.expression(&unary.argument, depth + 1)?;
        // The result is a boolean or a number, even when the input was a long storage string.
        let kind = if matches!(unary.operator, UnaryOperator::LogicalNot) {
            Kind::Other
        } else {
            Kind::Number
        };
        Ok((32, kind))
    }

    fn index(&mut self, expression: &Expression<'_>) -> Result<(), Failure> {
        self.bump()?;
        match expression {
            Expression::NumericLiteral(literal) => {
                if !literal.value.is_finite() || literal.value < 0.0 || literal.value.fract() != 0.0 {
                    return Err(Failure::Script);
                }
                if literal.value > MAX_ARRAY_INDEX as f64 {
                    return Err(Failure::Limit);
                }
                Ok(())
            }
            Expression::Identifier(identifier) => {
                let name = identifier.name.as_str();
                if name == "event" {
                    return Err(Failure::Script);
                }
                match self.lookup(name) {
                    Some((_, Kind::Number)) => Ok(()),
                    _ => Err(Failure::Script),
                }
            }
            _ => Err(Failure::Script),
        }
    }

    fn member(&mut self, expression: &Expression<'_>, depth: usize) -> Result<(u64, Kind), Failure> {
        let mut steps = Vec::new();
        let mut current = expression;
        let mut nested_depth = depth;
        let mut first = true;
        let root;
        loop {
            match current {
                Expression::StaticMemberExpression(member) => {
                    if member.optional {
                        return Err(Failure::Script);
                    }
                    if !first {
                        if nested_depth > MAX_AST_DEPTH {
                            return Err(Failure::Limit);
                        }
                        self.bump()?;
                        nested_depth += 1;
                    }
                    first = false;
                    if steps.len() >= MAX_MEMBER_CHAIN {
                        return Err(Failure::Limit);
                    }
                    steps.push(Step::Key(member.property.name.as_str()));
                    current = &member.object;
                }
                Expression::ComputedMemberExpression(member) => {
                    if member.optional {
                        return Err(Failure::Script);
                    }
                    if !first {
                        if nested_depth > MAX_AST_DEPTH {
                            return Err(Failure::Limit);
                        }
                        self.bump()?;
                        nested_depth += 1;
                    }
                    first = false;
                    if steps.len() >= MAX_MEMBER_CHAIN {
                        return Err(Failure::Limit);
                    }
                    self.index(&member.expression)?;
                    steps.push(Step::Index);
                    current = &member.object;
                }
                Expression::Identifier(identifier) => {
                    root = identifier.name.as_str();
                    break;
                }
                _ => return Err(Failure::Script),
            }
        }
        self.bump()?;
        steps.reverse();

        if root == "event" {
            let Some(Step::Key(first_key)) = steps.first().copied() else {
                return Err(Failure::Script);
            };
            match first_key {
                "action" | "points" => {
                    if steps.len() != 1 {
                        return Err(Failure::Script);
                    }
                }
                "text" => {
                    if steps.len() > 2 {
                        return Err(Failure::Script);
                    }
                    if let Some(step) = steps.get(1) {
                        match step {
                            Step::Key(key) if safe_key(key) && safe_member(key) => {}
                            _ => return Err(Failure::Script),
                        }
                    }
                }
                "values" | "storage" => {
                    if steps.len() > 2 {
                        return Err(Failure::Script);
                    }
                    if let Some(step) = steps.get(1) {
                        match step {
                            Step::Key(key) if safe_key(key) => {}
                            _ => return Err(Failure::Script),
                        }
                    }
                }
                "document" => {
                    if steps.len() > 2 {
                        return Err(Failure::Script);
                    }
                    if let Some(step) = steps.get(1) {
                        match step {
                            Step::Key(key)
                                if matches!(*key, "pages" | "page" | "width" | "height" | "title" | "selection") => {}
                            _ => return Err(Failure::Script),
                        }
                    }
                }
                "context" => {
                    if steps.len() >= 2 {
                        let Step::Key(key) = steps[1] else {
                            return Err(Failure::Script);
                        };
                        if !matches!(
                            key,
                            "revision"
                                | "page"
                                | "width"
                                | "height"
                                | "annotations"
                                | "outline"
                                | "lines"
                                | "anchor"
                                | "preview"
                                | "query"
                                | "table"
                        ) {
                            return Err(Failure::Script);
                        }
                        for step in &steps[2..] {
                            if let Step::Key(name) = step
                                && (!safe_key(name) || !safe_member(name))
                            {
                                return Err(Failure::Script);
                            }
                        }
                    }
                }
                _ => return Err(Failure::Script),
            }
            let cost = match first_key {
                "storage" if steps.len() == 1 => 4096,
                "storage" => 64,
                "document" if steps.len() == 1 => 1536,
                "document" if step_key(steps.get(1)) == Some("selection") => 1024,
                "document" if step_key(steps.get(1)) == Some("title") => 256,
                "values" if steps.len() == 1 => 6144,
                "context" if steps.len() == 1 => CONTEXT_COST,
                "context" => 32,
                "action" => 64,
                "text" if steps.len() == 1 => 256,
                _ => 32,
            };
            let kind = match first_key {
                "action" | "text" => {
                    if step_key(steps.get(1)) == Some("length") {
                        Kind::Number
                    } else {
                        Kind::Text
                    }
                }
                "points" => Kind::Number,
                "values" if steps.len() == 2 => Kind::Number,
                "storage" if steps.len() == 2 => Kind::Text,
                "document" => match step_key(steps.get(1)) {
                    Some("pages" | "page" | "width" | "height") => Kind::Number,
                    Some("title" | "selection") => Kind::Text,
                    _ => Kind::Other,
                },
                "context" => {
                    let mut kind = Kind::Context;
                    for step in &steps[1..] {
                        kind = member_kind(kind, *step);
                    }
                    kind
                }
                _ => Kind::Other,
            };
            return Ok((cost, kind));
        }

        let (cost, mut kind) = {
            let (binding, kind) = self.lookup(root).ok_or(Failure::Script)?;
            (binding.cost, kind)
        };
        if steps.is_empty() {
            return Err(Failure::Script);
        }
        for step in &steps {
            if let Step::Key(property) = step
                && !safe_member(property)
            {
                return Err(Failure::Script);
            }
        }
        for step in &steps {
            kind = member_kind(kind, *step);
        }
        Ok((cost, kind))
    }

    fn object(&mut self, object: &ObjectExpression<'_>, depth: usize) -> Result<u64, Failure> {
        if depth > MAX_AST_DEPTH {
            return Err(Failure::Limit);
        }
        if object.properties.len() > MAX_COLLECTION_ITEMS {
            return Err(Failure::Limit);
        }
        let mut cost = 1u64;
        let mut seen = BTreeSet::new();
        for item in &object.properties {
            self.bump()?;
            let ObjectPropertyKind::ObjectProperty(property) = item else {
                return Err(Failure::Script);
            };
            if property.kind != PropertyKind::Init || property.method || property.shorthand || property.computed {
                return Err(Failure::Script);
            }
            let (key, key_cost) = match &property.key {
                PropertyKey::StaticIdentifier(identifier) => {
                    let name = identifier.name.as_str();
                    if !safe_key(name) {
                        return Err(Failure::Script);
                    }
                    (name.to_owned(), 1u64)
                }
                PropertyKey::StringLiteral(literal) => {
                    let Some(name) = literal.value.as_str() else {
                        return Err(Failure::Script);
                    };
                    if !safe_key(name) {
                        return Err(Failure::Script);
                    }
                    let size = u64::from(literal.span.end.saturating_sub(literal.span.start)).max(1);
                    (name.to_owned(), size)
                }
                _ => return Err(Failure::Script),
            };
            if !seen.insert(key) {
                return Err(Failure::Script);
            }
            let (value, _) = self.expression(&property.value, depth + 1)?;
            cost = add_cost(cost, key_cost)?;
            cost = add_cost(cost, value)?;
        }
        Ok(cost)
    }

    fn array(&mut self, array: &ArrayExpression<'_>, depth: usize) -> Result<u64, Failure> {
        if depth > MAX_AST_DEPTH {
            return Err(Failure::Limit);
        }
        if array.elements.len() > MAX_COLLECTION_ITEMS {
            return Err(Failure::Limit);
        }
        let mut cost = 1u64;
        for element in &array.elements {
            let Some(expression) = element.as_expression() else {
                return Err(Failure::Script);
            };
            let (item, _) = self.expression(expression, depth + 1)?;
            cost = add_cost(cost, item)?;
        }
        Ok(cost)
    }
}

fn step_key<'a>(step: Option<&Step<'a>>) -> Option<&'a str> {
    match step {
        Some(Step::Key(name)) => Some(*name),
        _ => None,
    }
}

fn joined_kind(left: Kind, right: Kind) -> Kind {
    if left == right {
        return left;
    }
    // A mixed branch must not turn a string or object into a statically numeric
    // value: that would erase its expansion cost before VM result copy-out.
    // Empty object defaults preserve only the host's known context shape.
    match (left, right) {
        (kind @ (Kind::Context | Kind::ContextQuery | Kind::ContextTable), Kind::EmptyObject)
        | (Kind::EmptyObject, kind @ (Kind::Context | Kind::ContextQuery | Kind::ContextTable)) => kind,
        _ => Kind::Other,
    }
}

fn member_kind(kind: Kind, step: Step<'_>) -> Kind {
    match (kind, step) {
        (Kind::Context, Step::Key("query")) => Kind::ContextQuery,
        (Kind::Context, Step::Key("table")) => Kind::ContextTable,
        (Kind::Context, Step::Key("page" | "width" | "height")) => Kind::Number,
        (
            Kind::ContextQuery,
            Step::Key(
                "issues" | "vertices" | "words" | "paths" | "fonts" | "colors" | "fields" | "tags" | "boxes" | "images",
            ),
        ) => Kind::Array,
        (Kind::ContextTable, Step::Key("rows" | "values" | "series")) => Kind::Array,
        (Kind::ContextTable, Step::Key("heading" | "label")) => Kind::Text,
        (Kind::Array, Step::Key("length")) => Kind::Number,
        _ => Kind::Other,
    }
}

fn is_array_callee(callee: &Expression<'_>) -> bool {
    matches!(callee, Expression::Identifier(identifier) if identifier.name.as_str() == "Array")
}

fn add_cost(left: u64, right: u64) -> Result<u64, Failure> {
    let total = left.saturating_add(right);
    if total > MAX_RESULT_UNITS {
        Err(Failure::Limit)
    } else {
        Ok(total)
    }
}

fn safe_key(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("__")
        && !matches!(
            name,
            "prototype"
                | "constructor"
                | "toString"
                | "toLocaleString"
                | "valueOf"
                | "hasOwnProperty"
                | "isPrototypeOf"
                | "propertyIsEnumerable"
        )
}

fn safe_member(name: &str) -> bool {
    safe_key(name)
        && !matches!(
            name,
            "apply"
                | "call"
                | "bind"
                | "caller"
                | "callee"
                | "arguments"
                | "eval"
                | "match"
                | "matchAll"
                | "search"
                | "replace"
                | "replaceAll"
                | "split"
                | "exec"
                | "test"
                | "compile"
                | "lastIndex"
                | "flags"
                | "source"
        )
}
