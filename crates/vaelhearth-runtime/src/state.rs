use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use vael_mod_tasks::StateHostBridge;
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

fn state_diag(code: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new(DiagnosticCategory::Runtime, code, message)
}

const STATE_FILE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StateFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    scopes: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

const fn default_version() -> u32 {
    STATE_FILE_VERSION
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: STATE_FILE_VERSION,
            scopes: BTreeMap::new(),
        }
    }
}

/// Persistent thread-safe JSON state store scoped by `workflow/task` or `workflow/job/task`.
#[derive(Debug)]
pub struct ProjectStateStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ProjectStateStore {
    /// Opens or initializes the state store at `<root>/.vaelhearth/state.json`.
    #[must_use]
    pub fn for_project(root: impl AsRef<Path>) -> Self {
        Self::with_path(root.as_ref().join(".vaelhearth").join("state.json"))
    }

    /// Opens or initializes the state store at an explicit file path.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Returns the backing state file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads all keys for `scope` coerced to plain strings for YAML predicate evaluation.
    ///
    /// # Errors
    /// Returns a diagnostic if the state file cannot be read or parsed.
    pub fn read_scope_strings(&self, scope: &str) -> Result<BTreeMap<String, String>, Diagnostic> {
        let entries = self.get_all(scope)?;
        Ok(entries
            .into_iter()
            .map(|(k, v)| (k, json_value_to_string(v)))
            .collect())
    }

    /// Returns every persisted scope and its key/value entries.
    ///
    /// # Errors
    /// Returns a diagnostic if the state file cannot be read or parsed.
    pub fn list_all_scopes(
        &self,
    ) -> Result<BTreeMap<String, BTreeMap<String, serde_json::Value>>, Diagnostic> {
        let _guard = self.lock_store()?;
        Ok(self.load_locked()?.scopes)
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, ()>, Diagnostic> {
        self.lock.lock().map_err(|err| {
            state_diag(
                "VH620",
                format!(
                    "state store mutex poisoned for `{}`: {err}",
                    self.path.display()
                ),
            )
        })
    }

    fn load_locked(&self) -> Result<StateFile, Diagnostic> {
        if !self.path.exists() {
            return Ok(StateFile::default());
        }
        let raw = fs::read_to_string(&self.path).map_err(|err| {
            state_diag(
                "VH621",
                format!("failed to read state file `{}`: {err}", self.path.display()),
            )
        })?;
        if raw.trim().is_empty() {
            return Ok(StateFile::default());
        }
        serde_json::from_str::<StateFile>(&raw).map_err(|err| {
            state_diag(
                "VH622",
                format!(
                    "failed to parse state file `{}`: {err}",
                    self.path.display()
                ),
            )
        })
    }

    fn save_locked(&self, state: &StateFile) -> Result<(), Diagnostic> {
        let parent = self.path.parent().ok_or_else(|| {
            state_diag(
                "VH623",
                format!(
                    "state path `{}` has no parent directory",
                    self.path.display()
                ),
            )
        })?;
        fs::create_dir_all(parent).map_err(|err| {
            state_diag(
                "VH624",
                format!(
                    "failed to create state directory `{}`: {err}",
                    parent.display()
                ),
            )
        })?;
        let serialized = serde_json::to_string_pretty(state).map_err(|err| {
            state_diag(
                "VH625",
                format!(
                    "failed to serialize state for `{}`: {err}",
                    self.path.display()
                ),
            )
        })?;
        let mut tmp = NamedTempFile::new_in(parent).map_err(|err| {
            state_diag(
                "VH626",
                format!(
                    "failed to create temp state file in `{}`: {err}",
                    parent.display()
                ),
            )
        })?;
        tmp.write_all(serialized.as_bytes()).map_err(|err| {
            state_diag("VH627", format!("failed to write temp state file: {err}"))
        })?;
        tmp.write_all(b"\n").map_err(|err| {
            state_diag(
                "VH628",
                format!("failed to flush temp state newline: {err}"),
            )
        })?;
        tmp.persist(&self.path).map_err(|err| {
            state_diag(
                "VH629",
                format!(
                    "failed to persist state file `{}`: {err}",
                    self.path.display()
                ),
            )
        })?;
        Ok(())
    }
}

impl StateHostBridge for ProjectStateStore {
    fn get(&self, scope: &str, key: &str) -> Result<Option<serde_json::Value>, Diagnostic> {
        let _guard = self.lock_store()?;
        let state = self.load_locked()?;
        Ok(state
            .scopes
            .get(scope)
            .and_then(|entries| entries.get(key))
            .cloned())
    }

    fn set(&self, scope: &str, key: &str, value: serde_json::Value) -> Result<(), Diagnostic> {
        let _guard = self.lock_store()?;
        let mut state = self.load_locked()?;
        state
            .scopes
            .entry(scope.to_owned())
            .or_default()
            .insert(key.to_owned(), value);
        self.save_locked(&state)
    }

    fn delete(&self, scope: &str, key: &str) -> Result<bool, Diagnostic> {
        let _guard = self.lock_store()?;
        let mut state = self.load_locked()?;
        let removed = state
            .scopes
            .get_mut(scope)
            .and_then(|entries| entries.remove(key))
            .is_some();
        if state.scopes.get(scope).is_some_and(BTreeMap::is_empty) {
            state.scopes.remove(scope);
        }
        if removed {
            self.save_locked(&state)?;
        }
        Ok(removed)
    }

    fn get_all(&self, scope: &str) -> Result<BTreeMap<String, serde_json::Value>, Diagnostic> {
        let _guard = self.lock_store()?;
        let state = self.load_locked()?;
        Ok(state.scopes.get(scope).cloned().unwrap_or_default())
    }

    fn replace_all(
        &self,
        scope: &str,
        entries: BTreeMap<String, serde_json::Value>,
    ) -> Result<(), Diagnostic> {
        let _guard = self.lock_store()?;
        let mut state = self.load_locked()?;
        if entries.is_empty() {
            state.scopes.remove(scope);
        } else {
            state.scopes.insert(scope.to_owned(), entries);
        }
        self.save_locked(&state)
    }

    fn clear(&self, scope: &str) -> Result<(), Diagnostic> {
        let _guard = self.lock_store()?;
        let mut state = self.load_locked()?;
        if state.scopes.remove(scope).is_some() {
            self.save_locked(&state)?;
        }
        Ok(())
    }

    fn list_scopes(&self) -> Result<Vec<String>, Diagnostic> {
        let _guard = self.lock_store()?;
        let state = self.load_locked()?;
        Ok(state.scopes.keys().cloned().collect())
    }
}

fn json_value_to_string(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text,
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn persists_scoped_state_and_strings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ProjectStateStore::for_project(dir.path());

        assert_eq!(
            store.list_scopes().expect("list empty"),
            Vec::<String>::new()
        );
        store
            .set("default/setup", "installed", json!(true))
            .expect("set bool");
        store
            .set("default/setup", "version", json!("1.2.3"))
            .expect("set version");
        store
            .set("default/build/compile", "target", json!("x86_64"))
            .expect("set step state");

        let reopened = ProjectStateStore::for_project(dir.path());
        assert_eq!(
            reopened.get("default/setup", "installed").expect("get"),
            Some(json!(true))
        );
        let strs = reopened
            .read_scope_strings("default/setup")
            .expect("read_scope_strings");
        assert_eq!(strs.get("installed").map(String::as_str), Some("true"));
        assert_eq!(strs.get("version").map(String::as_str), Some("1.2.3"));
        assert_eq!(
            reopened.list_scopes().expect("scopes"),
            vec![
                "default/build/compile".to_owned(),
                "default/setup".to_owned(),
            ]
        );

        let mut replacement = BTreeMap::new();
        replacement.insert("converged".to_owned(), json!("yes"));
        reopened
            .replace_all("default/setup", replacement)
            .expect("replace_all");
        assert!(
            reopened
                .get("default/setup", "version")
                .expect("get")
                .is_none()
        );
        assert!(
            reopened
                .delete("default/setup", "converged")
                .expect("delete")
        );
        assert!(
            !reopened
                .list_scopes()
                .expect("scopes")
                .contains(&"default/setup".to_owned())
        );

        reopened.clear("default/build/compile").expect("clear");
        assert_eq!(
            reopened.list_scopes().expect("empty scopes"),
            Vec::<String>::new()
        );
    }
}
