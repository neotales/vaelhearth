//! Vaelhearth-owned `vael:*` host modules.

pub mod cron;
pub mod hearth;
pub mod inventory;
pub mod ospm;
pub mod tasks;
pub mod tools;
pub mod vaults;

use std::sync::Arc;

use crate::host::HostRegistry;

/// Registers all built-in Vaelhearth `HostModule`s (`vael:hearth`, `vael:tasks`,
/// `vael:tools`, `vael:ospm`, `vael:vaults`, `vael:inventory`, `vael:cron`).
pub fn register_default_modules(registry: &mut HostRegistry) {
    registry.register(Arc::new(hearth::HearthModule));
    registry.register(Arc::new(tasks::TasksModule));
    registry.register(Arc::new(tools::ToolsModule));
    registry.register(Arc::new(ospm::OspmModule));
    registry.register(Arc::new(vaults::VaultsModule));
    registry.register(Arc::new(inventory::InventoryModule));
    registry.register(Arc::new(cron::CronModule));
}
