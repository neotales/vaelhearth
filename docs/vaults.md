# Secret Vaults & `nv://` Resolution

Vaelhearth integrates encrypted secret storage through [`crates/vaelhearth-vaults`](../crates/vaelhearth-vaults/README.md) built over [`submodules/rs-vaults`](../submodules/rs-vaults/README.md), exposing:

- Lazy `nv://` URI resolution across `env:`, `vh inspect`, `vh exec`, and task execution.
- `vh vault` CLI commands for inspecting and mutating project secrets.
- The capability-gated [`vael:vaults`](js-api/vael-vaults.md) JS module (`vael-mod-vaults`).

---

## 1. Supported Vault Drivers Today

Currently, `VaultManager::from_project` wires two local age-encrypted vault drivers from `submodules/rs-vaults`:

| Driver (`driver:`) | Accepted Aliases | Underlying Crate | Storage Format | Supported Operations |
| --- | --- | --- | --- | --- |
| `age-json` | `age_json` | `neotales-vaults-age-json` | Age-encrypted JSON file on disk | `get`, `get_many`, `set`, `remove`, `list` (`keys`), `status` |
| `age-sqlite` | `age_sqlite`, `sqlite` | `neotales-vaults-age-sqlite` | Age-encrypted SQLite database on disk | `get`, `get_many`, `set`, `remove`, `list` (`keys`), `status` |

Any other `driver` string returns validation error **`VH351`** (`unsupported vault driver ...`).

### Not Yet Wired (`submodules/rs-vaults` Drivers)

`submodules/rs-vaults` includes additional provider crates that are **not yet wired** into `vaelhearth-vaults::VaultManager` (and have not been enabled in `vaelhearth-vaults/Cargo.toml`):

| Submodule Crate | Provider Target | Current Status in Vaelhearth |
| --- | --- | --- |
| `aws` (`submodules/rs-vaults/aws`) | AWS Secrets Manager | Not yet wired in `VaultManager` |
| `azure` (`submodules/rs-vaults/azure`) | Azure Key Vault | Not yet wired in `VaultManager` |
| `gcp` (`submodules/rs-vaults/gcp`) | Google Cloud Secret Manager | Not yet wired in `VaultManager` |
| `vault` (`submodules/rs-vaults/vault`) | HashiCorp Vault / OpenBao KV v2 | Not yet wired in `VaultManager` |
| `infisical` (`submodules/rs-vaults/infisical`) | Infisical Secrets API | Not yet wired in `VaultManager` |
| `keepass` (`submodules/rs-vaults/keepass`) | KeePass `.kdbx` database | Not yet wired in `VaultManager` |
| `vaultwarden` (`submodules/rs-vaults/vaultwarden`) | Vaultwarden / Bitwarden CLI | Not yet wired in `VaultManager` |
| `os` (`submodules/rs-vaults/os`) | OS credential store / keychain | Not yet wired in `VaultManager` |
| `local-json` (`submodules/rs-vaults/local-json`) | Plaintext/local JSON utility driver | Not yet wired in `VaultManager` |

---

## 2. Configuration & Age Key Material

Declare vaults in `vaelenv.yaml` or `vaelenv.ts` (`defineConfig`):

```yaml
format_version: 1

vaults:
  - name: local
    driver: age-json
    path: .vaelhearth/secrets.json.age
    identity: env:VAELHEARTH_AGE_KEY
    # optional; derived automatically from `identity` if omitted:
    recipient: age1xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx

  - name: team
    driver: age-sqlite
    path: secrets/team.sqlite.age
    identity: ./keys/age.key

env:
  API_TOKEN: nv://local/api_token
```

Or in `vaelenv.ts`:

```ts
import { defineConfig } from "vael:hearth";
import { get as getSecret } from "vael:vaults";

export default defineConfig({
  vaults: [
    {
      name: "local",
      driver: "age-json",
      path: ".vaelhearth/secrets.json.age",
      identity: "./keys/age.key",
    },
  ],
  env: {
    API_TOKEN: "nv://local/api_token",
  },
  tasks: {
    show_len: {
      run() {
        const tok = getSecret("nv://local/api_token");
        console.log("token bytes:", tok.length);
      },
    },
  },
});
```

### `identity` & `recipient` Resolution Rules

Both `identity` (expects `AGE-SECRET-KEY-` prefix) and optional `recipient` (expects `age1` prefix) accept three forms:

1. **Inline key material:** Value starting directly with `AGE-SECRET-KEY-` or `age1`.
2. **Environment variable (`env:<VAR>`):** Reads `VAR` from process environment (`VH405` if unset) and selects the first non-empty, non-`#` comment line matching the prefix.
3. **File path:** Relative paths resolve against `project_root` (`VH406` if unreadable, `VH355` if no matching line exists after ignoring blank lines and `#` comments).

If `recipient` is omitted, `VaultManager` derives the `age1...` public recipient automatically from `parsed_identity` (`VH356` if derivation fails). Relative vault `path` values also resolve from `project_root`, and parent directories are created automatically.

---

## 3. `nv://` URI Scheme & Lazy Resolution

- **Canonical form:** `nv://<vault>/secrets/<key>` (optional `?query` preserved).
- **Shorthand form:** `nv://<vault>/<key>` (two path segments) automatically canonicalizes to `nv://<vault>/secrets/<key>`.
- **Validation:** Any URI not starting with `nv://` fails with `VH352`.
- **Env integration:** Environment entries whose resolved value begins with `nv://` (e.g. `API_TOKEN: nv://local/api_token`) are resolved lazily during environment composition (`vh inspect`, `vh exec`, task/job execution) and marked as redacted secrets. Note that keys stored as literal `$...` or interpolated expressions must start with `nv://` after expansion to trigger vault lookup.

---

## 4. Redaction & Trust Capability Enforcement

- **Automatic Redaction:** Every value returned by `VaultManager::get`, `get_uri`, `get_many_uris`, or passed through `VaultBridgeImpl::set` is immediately registered with `SecretRedactor`. Captured stdout/stderr and diagnostics replace occurrences with `[REDACTED]`.
- **Safe CLI Inspection:** `vh vault get <vault> <key>` prints `[REDACTED]` by default unless `--reveal` is explicitly passed. `vh inspect` marks resolved `nv://` entries without printing raw secret bytes.
- **Strict Trust Policy (`--strict-trust`):** Inside JS (`vael:vaults`), `get`, `getMany`, and `list` require `Capability::VaultRead`, while `set` and `remove` require `Capability::VaultWrite` (`VH501` when ungranted).

---

## 5. Vault CLI Reference

- **`vh vault list`** — List declared vaults (`name`, `driver`, resolved `path`).
- **`vh vault status`** — Probe every declared vault and report readiness + key count (or error message).
- **`vh vault keys <vault> [--prefix <p>]`** — List sorted secret keys inside `<vault>`.
- **`vh vault get <vault> <key> [--reveal]`** — Read a secret (`[REDACTED]` unless `--reveal`).
- **`vh vault set <vault> <key> <value>`** — Store or update a secret in `<vault>`.
- **`vh vault remove <vault> <key>`** — Delete a secret from `<vault>`.

For JS helper signatures, see [`docs/js-api/vael-vaults.md`](js-api/vael-vaults.md).
