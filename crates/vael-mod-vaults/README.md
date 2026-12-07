# `vael-mod-vaults`

Standalone, embedder-agnostic `vael:vaults` QuickJS host module and `VaultHostBridge` trait, extracted for reuse across Vaelhearth, Vaelflow, and future VaelJS-backed tools.

## Responsibilities

- Defines `VaultHostBridge` (`get`, `get_many`, `set`, `remove`, `list`, `vaults`).
- Builds the frozen `vael:vaults` JS object via `build_vaults_object(ctx, bridge, policy, redactor)`.
- Enforces `Capability::VaultRead` and `Capability::VaultWrite` via `vaelhearth-policy::CapabilityPolicy`.
- Automatically registers all retrieved or written secret strings with `SecretRedactor` so secrets are masked across logs and diagnostics.

## Usage

Implement `VaultHostBridge` on your vault registry (e.g. `vaelhearth-vaults::VaultManager`) and register `vael:vaults` in your QuickJS host registry using `build_vaults_object`. See [JavaScript API docs](../../docs/js-api/vael-vaults.md).
