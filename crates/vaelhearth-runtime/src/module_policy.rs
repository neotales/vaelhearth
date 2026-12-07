//! Resolution of [`JsModulePolicy`] across CLI flags, environment variables,
//! project local config (`.vaelenv.local.toml`), and global config (`config.toml`).

use std::path::{Path, PathBuf};

use vaelhearth_js::JsModulePolicy;

/// Explicit CLI / programmatic overrides applied atop env vars and TOML config.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JsModulePolicyOverrides {
    pub allow_npm: Option<bool>,
    pub allow_github: Option<bool>,
    pub offline: Option<bool>,
    pub frozen_lockfile: Option<bool>,
    pub npm_registry_origin: Option<String>,
}

/// Resolves the effective [`JsModulePolicy`] using precedence:
/// `CLI overrides > env vars > <project_root>/.vaelenv.local.toml > global config.toml > defaults`.
#[must_use]
pub fn resolve_js_module_policy(
    project_root: Option<&Path>,
    overrides: &JsModulePolicyOverrides,
) -> JsModulePolicy {
    let mut policy = JsModulePolicy::default();
    let global_path = global_config_path();
    apply_toml_config(&global_path, &mut policy);

    if let Some(root) = project_root {
        let local_path = root.join(".vaelenv.local.toml");
        apply_toml_config(&local_path, &mut policy);
    }

    apply_env_vars(&mut policy);
    apply_overrides(overrides, &mut policy);

    let cache_root = runtime_cache_home();
    if policy.remote_cache_dir.is_none() {
        policy.remote_cache_dir = Some(cache_root.join("js-remote"));
    }
    if policy.npm_cache_dir.is_none() {
        policy.npm_cache_dir = Some(cache_root.join("npm-packages"));
    }
    policy
}

fn global_config_path() -> PathBuf {
    let base = std::env::var_os("VAELHEARTH_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join(".config"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-config"));
    base.join("vaelhearth").join("config.toml")
}

fn runtime_cache_home() -> PathBuf {
    std::env::var_os("VAELHEARTH_CACHE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join("vaelhearth"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join(".cache").join("vaelhearth"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-cache"))
}

fn parse_bool_str(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_toml_bool(val: &toml::Value) -> Option<bool> {
    match val {
        toml::Value::Boolean(b) => Some(*b),
        toml::Value::String(s) => parse_bool_str(s),
        toml::Value::Integer(n) => Some(*n != 0),
        _ => None,
    }
}

fn apply_toml_config(path: &Path, policy: &mut JsModulePolicy) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return;
    };
    let Some(js) = table.get("js").and_then(toml::Value::as_table) else {
        return;
    };

    if let Some(v) = js.get("allow_npm").and_then(parse_toml_bool) {
        policy.allow_npm = v;
    }
    if let Some(v) = js
        .get("allow_github")
        .or_else(|| js.get("allow_remote"))
        .and_then(parse_toml_bool)
    {
        policy.allow_github = v;
    }
    if let Some(v) = js.get("offline").and_then(parse_toml_bool) {
        policy.offline = v;
    }
    if let Some(v) = js.get("frozen_lockfile").and_then(parse_toml_bool) {
        policy.frozen_lockfile = v;
    }
    if let Some(origin) = js
        .get("npm_registry")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        policy.npm_registry_origin = Some(origin.to_owned());
    }
}

fn read_env_bool(key: &str) -> Option<bool> {
    std::env::var(key).ok().and_then(|s| parse_bool_str(&s))
}

fn apply_env_vars(policy: &mut JsModulePolicy) {
    if let Some(v) = read_env_bool("VAELHEARTH_ALLOW_NPM") {
        policy.allow_npm = v;
    }
    if let Some(v) = read_env_bool("VAELHEARTH_ALLOW_GITHUB")
        .or_else(|| read_env_bool("VAELHEARTH_ALLOW_REMOTE"))
    {
        policy.allow_github = v;
    }
    if let Some(v) = read_env_bool("VAELHEARTH_OFFLINE") {
        policy.offline = v;
    }
    if let Some(v) = read_env_bool("VAELHEARTH_FROZEN_LOCKFILE") {
        policy.frozen_lockfile = v;
    }
    if let Ok(origin) = std::env::var("VAELHEARTH_NPM_REGISTRY") {
        let trimmed = origin.trim();
        if !trimmed.is_empty() {
            policy.npm_registry_origin = Some(trimmed.to_owned());
        }
    }
}

fn apply_overrides(overrides: &JsModulePolicyOverrides, policy: &mut JsModulePolicy) {
    if let Some(v) = overrides.allow_npm {
        policy.allow_npm = v;
    }
    if let Some(v) = overrides.allow_github {
        policy.allow_github = v;
    }
    if let Some(v) = overrides.offline {
        policy.offline = v;
    }
    if let Some(v) = overrides.frozen_lockfile {
        policy.frozen_lockfile = v;
    }
    if let Some(origin) = &overrides.npm_registry_origin {
        let trimmed = origin.trim();
        if !trimmed.is_empty() {
            policy.npm_registry_origin = Some(trimmed.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_applies_global_local_and_cli_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let global_file = dir.path().join("global.toml");
        let local_dir = dir.path().join("proj");
        std::fs::create_dir_all(&local_dir).unwrap();
        let local_file = local_dir.join(".vaelenv.local.toml");

        std::fs::write(
            &global_file,
            "[js]\nallow_npm = \"true\"\nallow_github = false\noffline = false\n",
        )
        .unwrap();
        std::fs::write(
            &local_file,
            "[js]\nallow_github = true\nfrozen_lockfile = \"yes\"\n",
        )
        .unwrap();

        let mut policy = JsModulePolicy::default();
        apply_toml_config(&global_file, &mut policy);
        apply_toml_config(&local_file, &mut policy);
        assert!(policy.allow_npm);
        assert!(policy.allow_github);
        assert!(policy.frozen_lockfile);
        assert!(!policy.offline);

        let overrides = JsModulePolicyOverrides {
            allow_npm: Some(false),
            offline: Some(true),
            ..JsModulePolicyOverrides::default()
        };
        apply_overrides(&overrides, &mut policy);
        assert!(!policy.allow_npm);
        assert!(policy.allow_github);
        assert!(policy.offline);
    }
}
