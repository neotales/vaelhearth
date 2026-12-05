//! CLI handlers for `vh vault`.

use std::path::Path;

use clap::Subcommand;
use vaelhearth_core::Diagnostic;
use vaelhearth_policy::{REDACTED_PLACEHOLDER, SecretRedactor};
use vaelhearth_runtime::load_project;
use vaelhearth_vaults::VaultManager;

use crate::OutputFormat;

#[derive(Debug, Subcommand)]
pub(crate) enum VaultCommands {
    /// List vaults configured on the active project
    List,
    /// Probe configured vaults and report readiness and secret counts
    Status,
    /// List secret keys inside a vault
    Keys {
        vault: String,
        #[arg(long = "prefix")]
        prefix: Option<String>,
    },
    /// Read a secret value (masked by default unless `--reveal` is passed)
    Get {
        vault: String,
        key: String,
        #[arg(long = "reveal")]
        reveal: bool,
    },
    /// Store or update a secret value in a vault
    Set {
        vault: String,
        key: String,
        value: String,
    },
    /// Remove a secret from a vault
    Remove { vault: String, key: String },
}

pub(crate) fn handle_vault_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    sub: VaultCommands,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let mgr = VaultManager::from_project(&loaded.discovered.root, &loaded.project)?;
    match sub {
        VaultCommands::List => {
            let items = mgr.list_vaults();
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(items).unwrap_or_default()
                );
            } else {
                for item in items {
                    let loc = item.path.as_deref().unwrap_or("-");
                    println!("{:<16} {:<12} {}", item.name, item.driver, loc);
                }
            }
            Ok(0)
        }
        VaultCommands::Status => Ok(cmd_vault_status(&mgr, format)),
        VaultCommands::Keys { vault, prefix } => {
            let keys = mgr.keys(&vault, prefix.as_deref())?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&keys).unwrap_or_default()
                );
            } else {
                for k in keys {
                    println!("{k}");
                }
            }
            Ok(0)
        }
        VaultCommands::Get { vault, key, reveal } => {
            let redactor = SecretRedactor::new();
            let value = mgr.get(&vault, &key, &redactor)?;
            let shown = if reveal {
                value
            } else {
                REDACTED_PLACEHOLDER.to_owned()
            };
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({
                        "vault": vault,
                        "key": key,
                        "value": shown,
                        "revealed": reveal,
                    })
                );
            } else {
                println!("{shown}");
            }
            Ok(0)
        }
        VaultCommands::Set { vault, key, value } => {
            mgr.set(&vault, &key, &value)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({ "vault": vault, "key": key, "set": true })
                );
            } else {
                println!("set {key} in {vault}");
            }
            Ok(0)
        }
        VaultCommands::Remove { vault, key } => {
            mgr.remove(&vault, &key)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({ "vault": vault, "key": key, "removed": true })
                );
            } else {
                println!("removed {key} from {vault}");
            }
            Ok(0)
        }
    }
}

fn cmd_vault_status(mgr: &VaultManager, format: OutputFormat) -> i32 {
    let items = mgr.status();
    let all_ok = items.iter().all(|s| s.ready);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_default()
        );
    } else {
        for item in &items {
            if item.ready {
                println!(
                    "{:<16} {:<12} ok ({} keys)",
                    item.name,
                    item.driver,
                    item.key_count.unwrap_or(0)
                );
            } else {
                println!(
                    "{:<16} {:<12} ERROR ({})",
                    item.name,
                    item.driver,
                    item.error.as_deref().unwrap_or("unknown")
                );
            }
        }
    }
    if all_ok { 0 } else { 6 }
}
