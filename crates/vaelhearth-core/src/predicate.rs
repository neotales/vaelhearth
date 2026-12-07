//! Closed, deterministic predicate evaluator for task/job `if` and `force` conditions.
//!
//! Never spawns a subprocess, renders a template, or evaluates arbitrary code.

use std::collections::BTreeMap;

use indexmap::IndexMap;

use crate::diagnostics::{Diagnostic, DiagnosticCategory};
use crate::model::TaskOutcome;

/// Runtime state visible to `if` and `force` predicates.
#[derive(Clone, Debug)]
pub struct PredicateContext<'a> {
    pub environment: &'a IndexMap<String, String>,
    pub context: &'a str,
    pub inputs: &'a BTreeMap<String, String>,
    pub matrix: &'a BTreeMap<String, String>,
    pub state: &'a BTreeMap<String, String>,
    pub outcomes: &'a BTreeMap<String, TaskOutcome>,
    pub outputs: &'a BTreeMap<String, BTreeMap<String, String>>,
    pub args: &'a [String],
}

impl PredicateContext<'_> {
    /// Returns whether all recorded outcomes so far are non-failing.
    #[must_use]
    pub fn success(&self) -> bool {
        self.outcomes.values().all(|outcome| {
            matches!(
                outcome,
                TaskOutcome::Planned
                    | TaskOutcome::Succeeded
                    | TaskOutcome::Skipped
                    | TaskOutcome::Blocked
            )
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Bool(bool),
    Eq,
    Ne,
    And,
    Or,
    Not,
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Result<Vec<Token>, Diagnostic> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::Eq);
                i += 2;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::Ne);
                i += 2;
            }
            '!' => {
                tokens.push(Token::Not);
                i += 1;
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                tokens.push(Token::And);
                i += 2;
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                tokens.push(Token::Or);
                i += 2;
            }
            '\'' | '"' => {
                let quote = ch;
                i += 1;
                let mut val = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let c = chars[i];
                    if c == '\\'
                        && let Some(&next) = chars.get(i + 1)
                    {
                        val.push(next);
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        closed = true;
                        i += 1;
                        break;
                    }
                    val.push(c);
                    i += 1;
                }
                if !closed {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH320",
                        "unterminated string literal in predicate",
                    ));
                }
                tokens.push(Token::Str(val));
            }
            c if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || chars[i] == '_'
                        || chars[i] == '.'
                        || chars[i] == '-')
                {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                match word.as_str() {
                    "true" => tokens.push(Token::Bool(true)),
                    "false" => tokens.push(Token::Bool(false)),
                    _ => tokens.push(Token::Ident(word)),
                }
            }
            other => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH321",
                    format!("unexpected character {other:?} in predicate"),
                ));
            }
        }
    }
    Ok(tokens)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Value {
    Bool(bool),
    Str(String),
}

impl Value {
    fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Str(s) => !s.is_empty() && s != "false" && s != "0",
        }
    }

    fn equals(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bool(a), Self::Str(b)) | (Self::Str(b), Self::Bool(a)) => {
                (*a && b == "true") || (!*a && b == "false")
            }
        }
    }
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    ctx: &'a PredicateContext<'a>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<Value, Diagnostic> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = Value::Bool(left.as_bool() || right.as_bool());
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Value, Diagnostic> {
        let mut left = self.parse_eq()?;
        while matches!(self.peek(), Some(Token::And)) {
            self.pos += 1;
            let right = self.parse_eq()?;
            left = Value::Bool(left.as_bool() && right.as_bool());
        }
        Ok(left)
    }

    fn parse_eq(&mut self) -> Result<Value, Diagnostic> {
        let mut left = self.parse_unary()?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Token::Eq | Token::Ne => {
                    self.pos += 1;
                    let right = self.parse_unary()?;
                    let eq = left.equals(&right);
                    left = Value::Bool(if op == Token::Eq { eq } else { !eq });
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Value, Diagnostic> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.pos += 1;
            let inner = self.parse_unary()?;
            return Ok(Value::Bool(!inner.as_bool()));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Value, Diagnostic> {
        match self.peek().cloned() {
            Some(Token::LParen) => {
                self.pos += 1;
                let inner = self.parse_or()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH322",
                        "expected closing ')' in predicate",
                    ));
                }
                self.pos += 1;
                Ok(inner)
            }
            Some(Token::Bool(b)) => {
                self.pos += 1;
                Ok(Value::Bool(b))
            }
            Some(Token::Str(s)) => {
                self.pos += 1;
                Ok(Value::Str(s))
            }
            Some(Token::Ident(ident)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(Token::LParen))
                    && matches!(self.tokens.get(self.pos + 1), Some(Token::RParen))
                {
                    self.pos += 2;
                }
                Ok(self.resolve_ident(&ident))
            }
            _ => Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH323",
                "unexpected end of predicate or invalid token",
            )),
        }
    }

    fn resolve_ident(&self, ident: &str) -> Value {
        if ident == "always" {
            return Value::Bool(true);
        }
        if ident == "failure" {
            return Value::Bool(!self.ctx.success());
        }
        if ident == "success" {
            return Value::Bool(self.ctx.success());
        }
        if ident == "os" {
            return Value::Str(std::env::consts::OS.to_owned());
        }
        if ident == "context" {
            return Value::Str(self.ctx.context.to_owned());
        }
        if ident == "args" {
            return Value::Bool(!self.ctx.args.is_empty());
        }
        if let Some(rest) = ident.strip_prefix("args.") {
            if let Ok(index) = rest.parse::<usize>() {
                return Value::Str(self.ctx.args.get(index).cloned().unwrap_or_default());
            }
            return Value::Str(String::new());
        }
        if let Some(key) = ident.strip_prefix("env.") {
            return Value::Str(self.ctx.environment.get(key).cloned().unwrap_or_default());
        }
        if let Some(key) = ident.strip_prefix("inputs.") {
            return Value::Str(self.ctx.inputs.get(key).cloned().unwrap_or_default());
        }
        if let Some(key) = ident.strip_prefix("matrix.") {
            return Value::Str(self.ctx.matrix.get(key).cloned().unwrap_or_default());
        }
        if let Some(key) = ident.strip_prefix("state.") {
            return Value::Str(self.ctx.state.get(key).cloned().unwrap_or_default());
        }
        if let Some(rest) = ident.strip_prefix("outputs.")
            && let Some((task, key)) = rest.split_once('.')
        {
            let val = self
                .ctx
                .outputs
                .get(task)
                .and_then(|map| map.get(key))
                .cloned()
                .unwrap_or_default();
            return Value::Str(val);
        }
        // Fallback: treat bare identifier as env/input lookup or empty string.
        if let Some(v) = self.ctx.inputs.get(ident) {
            return Value::Str(v.clone());
        }
        if let Some(v) = self.ctx.environment.get(ident) {
            return Value::Str(v.clone());
        }
        Value::Str(String::new())
    }
}

/// Evaluates a predicate expression (`if` / `force`) safely without shell execution.
///
/// # Errors
///
/// Returns a validation diagnostic if the expression has syntax errors.
pub fn evaluate_predicate(expr: &str, ctx: &PredicateContext<'_>) -> Result<bool, Diagnostic> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Ok(true);
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        ctx,
    };
    let val = parser.parse_or()?;
    if parser.pos != tokens.len() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH324",
            "trailing tokens in predicate expression",
        ));
    }
    Ok(val.as_bool())
}

/// Returns true if `expr` references `always` or `failure` (so a job step may run after prior failure).
#[must_use]
pub fn predicate_mentions_always_or_failure(expr: &str) -> bool {
    let Ok(tokens) = tokenize(expr) else {
        return false;
    };
    tokens
        .iter()
        .any(|tok| matches!(tok, Token::Ident(name) if name == "always" || name == "failure"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_env_context_outputs_and_success() {
        let mut env = IndexMap::new();
        env.insert("CI".into(), "true".into());
        let mut inputs = BTreeMap::new();
        inputs.insert("target".into(), "linux".into());
        let mut outcomes = BTreeMap::new();
        outcomes.insert("lint".into(), TaskOutcome::Succeeded);
        let mut outputs = BTreeMap::new();
        let mut prep_out = BTreeMap::new();
        prep_out.insert("ready".into(), "yes".into());
        outputs.insert("prep".into(), prep_out);
        let args = vec!["--release".into()];
        let matrix = BTreeMap::from([("os".into(), "linux".into())]);
        let state = BTreeMap::from([("version".into(), "2".into())]);

        let ctx = PredicateContext {
            environment: &env,
            context: "prod",
            inputs: &inputs,
            matrix: &matrix,
            state: &state,
            outcomes: &outcomes,
            outputs: &outputs,
            args: &args,
        };

        assert!(
            evaluate_predicate(
                "success && success() && always && always() && !failure && !failure() && context == 'prod' && env.CI == true && outputs.prep.ready == 'yes' && matrix.os == 'linux' && state.version == '2' && args.0 == '--release'",
                &ctx
            )
            .unwrap()
        );
        assert!(!evaluate_predicate("!success || inputs.target == 'macos'", &ctx).unwrap());
        assert!(predicate_mentions_always_or_failure("always"));
        assert!(predicate_mentions_always_or_failure("failure()"));
        assert!(!predicate_mentions_always_or_failure("success"));
    }
}
