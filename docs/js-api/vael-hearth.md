# `vael:hearth`

Project configuration, resolved environment inspection/mutation, and secret redaction registration.

```ts
import { defineConfig, env, context, projectRoot, registerSecret } from "vael:hearth";
```

## Exports

### `defineConfig(config: ProjectConfig): ProjectConfig`

Registers or merges declarative configuration into the evaluated project manifest and returns `config` (so `export default defineConfig({ ... })` works).

> **Alias:** `defineEnv` is retained as a deprecated backwards-compatible alias for `defineConfig`.

Supported `ProjectConfig` properties:

- `context?: string` — default context override.
- `env?: Record<string, string | number | boolean | { value: string; secret?: boolean }>`
- `dotenv?: Array<string | { path: string; required?: boolean; os?: string; contexts?: string[] }>`
- `path?: Array<string | { prepend?: string; append?: string; os?: string; contexts?: string[] }>`
- `packages?: Array<string | PackageSpec> | Record<string, string | PackageSpec>` — shared Vaelget package declarations (list of `"pkg@version"` / `"provider:pkg"` / detailed objects, or map of `{ id: version | PackageSpec }`). Mutually exclusive with `tools`.
- `tools?: Array<string | ToolSpec>` — see [`vael:tools`](vael-tools.md#types) for full `ToolProvider`, `ToolTarget` (`"project" | "user" | "host"`), and mise/Aqua matching fields. Mutually exclusive with `packages`.
- `vaults?: Array<{ name: string; driver: string; path?: string; url?: string; identity?: string; recipient?: string; options?: Record<string, string> }>`
- `inventory?: { hosts?: Record<string, InventoryHostConfig>; groups?: Record<string, string[]> }`
- `remotes?: Array<{ name: string; url: string; commit: string; subdir?: string }>`
- `workspace?: { members?: string[]; exclude?: string[] }`
- `tasks?: Record<string, TaskDefinition>`
- `jobs?: Record<string, JobDefinition>`

### `env`

Scoped read/write view of the active task or script environment:

- `env.get(key: string): string | undefined`
- `env.set(key: string, value: string): void`
- `env.has(key: string): boolean`
- `env.all(): Record<string, string>`

### `context(): string`

Returns the active CLI context name (e.g. `"default"`, or the value passed to `--context`).

### `projectRoot(): string`

Returns the active working root path for the script/task (`cwd` when overridden on the task, otherwise the project root).

### `registerSecret(value: string): void`

Registers `value` with `SecretRedactor` so any occurrence is replaced with `[REDACTED]` in captured output and diagnostics.
