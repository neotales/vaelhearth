//! Secret key heuristics and runtime plaintext redaction.

use std::sync::{Arc, RwLock};

/// Replacement string used wherever a secret value is redacted.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// Returns true when an environment variable name suggests sensitive contents.
#[must_use]
pub fn should_redact_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "PRIVATE_KEY",
        "CREDENTIAL",
        "AUTH",
        "BEARER",
        "SIGNING_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// Thread-safe registry of resolved secret values to scrub from logs and reports.
#[derive(Clone, Debug, Default)]
pub struct SecretRedactor {
    secrets: Arc<RwLock<Vec<String>>>,
}

impl SecretRedactor {
    /// Creates an empty redactor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a secret plaintext value for redaction.
    pub fn register(&self, secret: impl AsRef<str>) {
        let value = secret.as_ref();
        if value.is_empty() {
            return;
        }
        let mut guard = self
            .secrets
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.iter().any(|existing| existing == value) {
            guard.push(value.to_owned());
            // Sort longest-first so compound secrets redact before substrings.
            guard.sort_by_key(|item| std::cmp::Reverse(item.len()));
        }
    }

    /// Scrubs all registered secret values from `text`.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let guard = self
            .secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_empty() || text.is_empty() {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        for secret in guard.iter() {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), REDACTED_PLACEHOLDER);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_heuristics_and_value_redaction_work() {
        assert!(should_redact_key("GITHUB_TOKEN"));
        assert!(should_redact_key("db_password"));
        assert!(!should_redact_key("APP_ENV"));

        let redactor = SecretRedactor::new();
        redactor.register("super-secret-value-123");
        redactor.register("secret");
        assert_eq!(
            redactor.redact_text("token=super-secret-value-123!"),
            "token=[REDACTED]!"
        );
    }
}
