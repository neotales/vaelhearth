# `vael:vaults`

Provided by the reusable [`vael-mod-vaults`](../../crates/vael-mod-vaults/README.md) crate backed by [`vaelhearth-vaults`](../../crates/vaelhearth-vaults/README.md) and `submodules/rs-vaults`. See [`docs/vaults.md`](../vaults.md) for vault configuration, key material resolution (`identity` / `recipient`), and the full driver matrix.

Every secret read or written through `vael:vaults` is automatically registered with `SecretRedactor` so values mask as `[REDACTED]`.

```ts
import { get, getMany, set, remove, list, vaults } from "vael:vaults";
```

## Supported Drivers & URI Canonicalization

- **Wired drivers today:** `age-json` (`age_json`) and `age-sqlite` (`age_sqlite`, `sqlite`).
- **Not yet wired (`submodules/rs-vaults`):** `aws`, `azure`, `gcp`, `vault` (OpenBao/HashiCorp KV v2), `infisical`, `keepass`, `vaultwarden`, `os`, `local-json`.
- **`nv://` canonicalization:** Two-segment shorthand `nv://<vault>/<key>` canonicalizes automatically to `nv://<vault>/secrets/<key>` (preserving `?query`). Non-`nv://` URIs fail with `VH352`.

## Exports

### `get(uri: string): string`

Requires `Capability::VaultRead`. Reads a secret value from an `nv://<vault>/<key>` URI and registers it with the redactor.

### `getMany(uris: string[]): Record<string, string>`

Requires `Capability::VaultRead`. Reads multiple `nv://` URIs in one call, registers each returned value with the redactor, and returns a map keyed by URI.

### `set(uri: string, value: string): void`

Requires `Capability::VaultWrite`. Registers `value` with the redactor and writes it to the target `nv://` URI.

### `remove(uri: string): void`

Requires `Capability::VaultWrite`. Deletes the secret at `uri`.

### `list(vault: string, prefix?: string): string[]`

Requires `Capability::VaultRead`. Lists secret keys inside `vault`, optionally filtered by `prefix`.

### `vaults(): string[]`

Returns the names of vaults configured in the current project.
