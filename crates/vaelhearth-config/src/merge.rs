//! Deterministic composition of layered project manifests.

use vaelhearth_core::Project;

/// Merges `overlay` onto `base`, keeping overlay precedence for matching keys.
#[must_use]
pub fn merge_projects(mut base: Project, overlay: Project) -> Project {
    if overlay.context.is_some() {
        base.context = overlay.context;
    }
    for entry in overlay.environment {
        if let Some(existing) = base
            .environment
            .iter_mut()
            .find(|item| item.key == entry.key)
        {
            *existing = entry;
        } else {
            base.environment.push(entry);
        }
    }
    base.dotenv.extend(overlay.dotenv);
    base.path.extend(overlay.path);
    for tool in overlay.tools {
        if let Some(existing) = base.tools.iter_mut().find(|t| t.id == tool.id) {
            *existing = tool;
        } else {
            base.tools.push(tool);
        }
    }
    for vault in overlay.vaults {
        if let Some(existing) = base.vaults.iter_mut().find(|v| v.name == vault.name) {
            *existing = vault;
        } else {
            base.vaults.push(vault);
        }
    }
    for (k, h) in overlay.inventory.hosts {
        base.inventory.hosts.insert(k, h);
    }
    for (k, g) in overlay.inventory.groups {
        base.inventory.groups.insert(k, g);
    }
    for remote in overlay.remotes {
        if let Some(existing) = base.remotes.iter_mut().find(|r| r.name == remote.name) {
            *existing = remote;
        } else {
            base.remotes.push(remote);
        }
    }
    for (k, v) in overlay.tasks {
        base.tasks.insert(k, v);
    }
    for (k, v) in overlay.jobs {
        base.jobs.insert(k, v);
    }
    if !overlay.workspace.members.is_empty() {
        base.workspace = overlay.workspace;
    }
    base
}
