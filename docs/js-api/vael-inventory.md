# `vael:inventory`

Inventory lookup and trust-enforced SSH client bridge connecting declared `inventory.hosts` entries directly to `vael:ssh`.

```ts
import { hosts, host, groups, connect, client } from "vael:inventory";
```

## Types

```ts
interface InventoryHostSummary {
  name: string;
  host: string;
  port: number;
  username: string;
  groups: string[];
  tags: string[];
  vars: Record<string, string>;
}

interface InventoryConnectOverrides {
  port?: number;
  username?: string;
  knownHosts?: string;
  password?: string;
  privateKey?: string;
  passphrase?: string;
  agent?: boolean;
  agentSocket?: string;
  connectTimeoutMs?: number;
  execTimeoutMs?: number;
}
```

## Exports

### `hosts(selector?: string): InventoryHostSummary[]`

Lists inventory hosts. When `selector` is provided:
- `"@tag"` filters hosts containing `tag`.
- `"group"` filters hosts belonging to `group`.

(Credential fields such as `password`, `privateKey`, and `passphrase` are intentionally omitted from summaries.)

### `host(name: string): InventoryHostSummary`

Returns metadata summary for host `name` or throws `VH404` if not declared.

### `groups(): Record<string, string[]>`

Returns all inventory groups mapped to their member host names.

### `connect(name: string, overrides?: InventoryConnectOverrides): SshConnection` *(alias `client`)*

1. Validates per-host trust via `TrustStore` (`--strict-trust` mode throws `VH502` when the project has no SSH host grants, or `VH503` when `name` is ungranted).
2. Resolves credentials (including `nv://` references and relative `private_key` / `known_hosts` paths, registering credential text for redaction).
3. Enforces `Capability::SshConnect` (`VH501` if missing in restricted mode) and opens the underlying `vael:ssh` connection (`execSync`, `closeSync`, `sftp.*Sync`).
