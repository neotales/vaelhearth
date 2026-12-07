# TypeScript IntelliSense, External Modules (`npm:` / `gh:`), and `node:*` Policy

Vaelhearth `.vaelenv.ts`, `vaelenv.ts`, and `use: vaeljs` scripts get full TypeScript autocomplete, type checking (`tsc --noEmit`), and hover docs in **VS Code, Cursor, Windsurf, VSCodium, Zed, and Neovim** with **zero editor extensions required**.

## Quick Setup (Zero Extensions)

### Option A: New TypeScript Project

```sh
vh init --kind ts
```

This creates:
- `.vaelenv.ts` (using `defineConfig` from `vael:hearth` and `task` from `vael:tasks`)
- `.vaelhearth/types/` (`index.d.ts`, `globals.d.ts`, and `vael/*.d.ts`, combining upstream `vaeljs-dts` Lite built-in declarations with Vaelhearth's host modules and `vael:exec.shellSync`)
- `tsconfig.json` configured with `"allowImportingTsExtensions": true`, `"noEmit": true`, and `"types": []`

### Option B: Existing Project

Generate or refresh declarations in an existing repo:

```sh
vh types init
```

Or emit a single self-contained `.d.ts` bundle to stdout (ideal for checking into a repository with no generated folders):

```sh
vh types > types/vaelhearth.d.ts
```

See the complete working starter in [`examples/ts-intellisense/`](../examples/ts-intellisense/README.md) (including `.vscode/tasks.json` for native VS Code Task Runner integration).

## Opt-In `npm:` and `gh:` / `github:` Shared Modules

To keep builds reproducible and capability-safe, both `npm:` and remote `gh:`/`github:` module imports are **disabled by default** (`allow_npm = false`, `allow_github = false`).

### Precedence (Highest -> Lowest)

1. **CLI flags (per-invocation):**
   - `--allow-npm` / `--no-npm`
   - `--allow-github` (alias `--allow-remote`) / `--no-github`
   - `--offline` (resolve strictly from local cache & `vael.lock`)
   - `--frozen-lockfile` (require pinned `vael.lock` entries without modifying the lockfile)
2. **Environment variables:**
   - `VAELHEARTH_ALLOW_NPM=1|true|false|0`
   - `VAELHEARTH_ALLOW_GITHUB=1|true|false|0` (alias `VAELHEARTH_ALLOW_REMOTE`)
   - `VAELHEARTH_OFFLINE=1|true`
   - `VAELHEARTH_FROZEN_LOCKFILE=1|true`
   - `VAELHEARTH_NPM_REGISTRY=https://...`
3. **Project local config (`.vaelenv.local.toml`):**
   ```toml
   [js]
   allow_npm = true
   allow_github = true
   frozen_lockfile = true
   ```
4. **Global user config (`$VAELHEARTH_CONFIG_HOME/vaelhearth/config.toml` or `~/.config/vaelhearth/config.toml`):**
   ```sh
   vh config set --global js.allow_npm true
   vh config set --global js.allow_github true
   ```

### Usage Examples

```ts
// Pinned GitHub module (TypeScript stripped automatically on load):
import { deployTasks } from "gh:acme/platform-tasks@v1.2.0/mod.ts";

// Content-verified npm ESM package (CAS-cached, zero node_modules, zero install scripts):
import { z } from "npm:zod@^3.24.0";
```

Wait-free offline & CI runs work out of the box when `vael.lock` and `$VAELHEARTH_CACHE_HOME/npm-packages` / `$VAELHEARTH_CACHE_HOME/js-remote` are populated.

## Decision on `node:*` Compatibility Modules

**`node:*` compatibility modules remain disabled in Vaelhearth (`VAELHEARTH` policy).**

Rationale:
1. **Capability & Isolation Guarantees:** Vaelhearth enforces explicit capability grants (`vaelhearth-policy`), isolated per-task environments (`TaskContext.env`), and secret redaction across subprocesses (`SecretRedactor`). Unscoped Node.js shims (`node:fs`, `node:child_process`, `node:process`) bypass those boundaries.
2. **Portability:** Shared tasks written against `vael:fs`, `vael:exec`, `vael:ssh`, `vael:resilience`, and `vael:results` behave identically across Vaelhearth, `vaelflow`, Linux, macOS, and Windows without Node.js semantics drift.
3. **Pure-ESM `npm:` Compatibility:** Modern pure-ESM npm utilities work natively via `vaeljs-npm` with zero `node_modules` and zero lifecycle scripts. If a dependency imports `node:*`, Vaelhearth fails fast with a clear diagnostic explaining how to replace it with `vael:*` or a zero-Node alternative. *(Future escalation to opt-in `--allow-node-compat` or `vaeljs-core` V8 remains tracked cleanly at the runtime boundary if ever required.)*

## Planned IDE Tooling

Zero-extension `.d.ts` + `.vscode/tasks.json` works today; see [`docs/TODO.md`](TODO.md) for the planned official **VS Code & OpenVSX Extension** (supporting VS Code, Cursor, Windsurf, VSCodium, etc.).
