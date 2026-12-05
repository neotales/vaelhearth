//! Structured diagnostics, categories, exit code mapping, and source provenance.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Exit code mapping matching the stable CLI contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Usage,
    Validation,
    NotFound,
    Trust,
    Tool,
    Runtime,
    Internal,
}

impl DiagnosticCategory {
    /// Returns the process exit code associated with this diagnostic category.
    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Usage => 2,
            Self::Validation => 3,
            Self::NotFound => 4,
            Self::Trust => 5,
            Self::Tool | Self::Runtime => 6,
            Self::Internal => 70,
        }
    }
}

/// Source file location for provenance and error reporting.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SourceSpan {
    pub path: String,
    pub line: u32,
    pub column: u32,
}

impl SourceSpan {
    /// Creates a new source span.
    #[must_use]
    pub fn new(path: impl Into<String>, line: u32, column: u32) -> Self {
        Self {
            path: path.into(),
            line,
            column,
        }
    }
}

impl fmt::Display for SourceSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            f.write_str(&self.path)
        } else if self.column == 0 {
            write!(f, "{}:{}", self.path, self.line)
        } else {
            write!(f, "{}:{}:{}", self.path, self.line, self.column)
        }
    }
}

/// A structured, redactable diagnostic produced across planning and execution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, thiserror::Error)]
pub struct Diagnostic {
    pub category: DiagnosticCategory,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
}

impl Diagnostic {
    /// Creates a diagnostic with a stable error code and message.
    #[must_use]
    pub fn new(
        category: DiagnosticCategory,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            category,
            code: code.into(),
            message: message.into(),
            span: None,
        }
    }

    /// Attaches a source span to this diagnostic.
    #[must_use]
    pub fn at(mut self, span: SourceSpan) -> Self {
        self.span = Some(span);
        self
    }

    /// Returns the CLI exit code for this diagnostic.
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        self.category.exit_code()
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.span {
            Some(span) => write!(f, "{}: [{}] {}", span, self.code, self.message),
            None => write!(f, "[{}] {}", self.code, self.message),
        }
    }
}
