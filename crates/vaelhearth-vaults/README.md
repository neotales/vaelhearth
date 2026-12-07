# `vaelhearth-vaults`

Encrypted secret vault manager built on [`submodules/rs-vaults`](../../submodules/rs-vaults/README.md) and implementing `vael_mod_vaults::VaultHostBridge`.

## Supported Drivers & Responsibilities

- **Wired drivers today:** `age-json` (`age_json`, via `neotales-vaults-age-json`) and `age-sqlite` (`age_sqlite` / `sqlite`, via `neotales-vaults-age-sqlite`). Cloud/external drivers in `submodules/rs-vaults` (`aws`, `azure`, `gcp`, `vault`, `infisical`, `keepass`, `vaultwarden`, `os`, `local-json`) are not yet wired in `VaultManager::from_project`.
- **Key material:** Resolves `identity` (`AGE-SECRET-KEY-...`) and optional `recipient` (`age1...`, auto-derived from `identity` if omitted) from inline strings, `env:<VAR>`, or project/absolute key files.
- **`nv://` resolution & redaction:** Canonicalizes `nv://<vault>/<key>` shorthand to `nv://<vault>/secrets/<key>`, resolves entries lazily during environment evaluation, and registers all plaintext secrets with `vaelhearth-policy::SecretRedactor`.
- **Policy gating:** Enforces `Capability::VaultRead` / `Capability::VaultWrite` (`VH501`) via `VaultBridgeImpl` for `vael:vaults` JS calls.

See [`docs/vaults.md`](../../docs/vaults.md) and [`docs/js-api/vael-vaults.md`](../../docs/js-api/vael-vaults.md).
