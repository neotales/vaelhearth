# `vaelhearth-js`

Embedded **VaelJS** (`QuickJS-NG` via `rquickjs`) runtime and host module wiring for `.vaelenv.ts` / `vaelenv.ts` configs and `use: vaeljs` tasks.

## Architecture

- Exposes a strictly `vael:*`-only module surface (`node:*` is disabled by default; opt-in `npm:`, GitHub/HTTP remote modules via `vaeljs-module-policy` + `vaeljs-npm` + `vaeljs-remote`), wired to `vaeljs 0.0.0-alpha.7` built-ins (`vael:error`, `vael:results`, `vael:concurrency`, `vael:resilience`, `vael:resilience/http`, `vael:chars`, `vael:slices`, `vael:strings`, `vael:fs`, `vael:exec`, `vael:ssh`, `vael:template`, `vael:fmt`, `vael:ansi`, `vael:assert`, `vael:path`, `vael:os`, `vael:uuid`, `vael:crypto`, `vael:archive`, `vael:fetch`, `vael:db`, `vael:db/migrate`).
- Combines a safe zero-Tokio native timer queue (`timers.rs`) driving `sleep`, `timeout`, and `vael:resilience` delayed retry policies with a lazy `#![forbid(unsafe_code)]` Tokio `AsyncReactor` (`reactor.rs`, borrowable via `VaelJsOptions::tokio_handle`) driving async `vael:db` (SQLite, PostgreSQL, MySQL, MariaDB, MSSQL) and `vael:db/migrate` operations.
- Re-exports and wires the shared standalone module crates:
  - [`vael-mod-ospm`](../vael-mod-ospm/README.md) (`vael:tools` & `vael:ospm`)
  - [`vael-mod-vaults`](../vael-mod-vaults/README.md) (`vael:vaults`)
  - [`vael-mod-tasks`](../vael-mod-tasks/README.md) (`vael:tasks`)
- Provides Vaelhearth host modules `vael:hearth`, `vael:inventory`, and `vael:cron`, plus `vael:exec` extensions (`shellSync` backed by `neotales-exec-script`).
- Executes sync or `async` JS `run()` handlers supporting `void`, `Error`, output `object`, `vael:results` (`ok`/`fail`), and `Promise<T>` equivalents.

See [`docs/js-api/README.md`](../../docs/js-api/README.md) for the JavaScript/TypeScript API reference.

## Portable `vael:env` vs legacy `vael:hearth`

Vaelhearth accepts two authoring doors in `.vaelenv.ts` / `vaelenv.ts` files.
They are **not aliases** and must not be mixed in one evaluation:

```ts
// Portable door: inert identity helpers from the shared `vaelenv` crate.
// Nothing registers on the call; Vaelhearth ingests the default export once.
import { defineConfig, definePackages } from "vael:env";

export default defineConfig({
  env: { APP_ENV: "development" },
  packages: definePackages(["neotales/ripgrep@14.1.0"]),
  tasks: {
    check: { run() { /* ... */ } },
  },
});
```

```ts
// Legacy door: `vael:hearth` registers/merges immediately
// (`defineEnv` is its deprecated alias) and exposes host methods
// (`env`, `context()`, `projectRoot()`, `registerSecret()`).
import { defineConfig } from "vael:hearth";

defineConfig({ env: { APP_ENV: "development" } });
```

Rules enforced through the real loader (`eval_config_file` and the
task/step/hook re-evaluation paths):

- **Mixed sources are rejected (VH604).** If an evaluation loads `vael:env`
  anywhere in its module graph (including via a helper module), also invokes
  any legacy registration (`vael:hearth`, `vael:tasks`, …), and exports a
  default, evaluation fails naming both sources — never merged, never
  silently discarded. Remove one door.
- **Legacy-only files keep legacy behaviour.** On config load, a registered
  config is the sole ingestion and a default export is ignored, including
  non-object defaults (`null`, `undefined`, numbers), which stay silently
  ignored when `vael:env` is absent. On handler/step/hook re-evaluation the
  pre-existing semantics are preserved: an object default ingests over the
  registration, so its handlers replace the registered ones at invocation.
- **Portable-only files** ingest the default exactly once; a present
  non-object default on this new door fails VH604 instead of being ignored.
- **Types:** `vh types` emits `vael/env.d.ts` exactly once, sourced from the
  shared `vaelenv` crate's `MODULE_DTS`. Do not add a second `vael:env`
  declaration to a project's type output. Repeatable strict gate (pinned
  TypeScript 7.1.2 installed into scratch; needs `cargo` and `bun` once):
  `vjs eng/check-vael-env-types.vts` — proves the single emitted
  declaration and strict named+default imports, plus a negative
  schema-version assertion.
- **Host restrictions still apply** to portable declarations: Vaelhearth
  keeps its strict static root, string `context`, `vaults[]`, rejection of
  simultaneous `tools`/`packages` and of `ensure: absent`, its discovery
  order (TS, MTS, JS, YAML/YML, TOML, JSON/JSONC, bare `.vaelenv`; no
  auto VTS/VJS, MJS explicit-only; explicit directories never climb;
  private `.local` overlays stay separate), and its lossy tool conversion
  (dropping arch, dependencies, reboot, demands and side-by-side). Schema
  or type acceptance does not imply Vaelhearth acceptance.
- **Compatibility notes:** discovery probe errors other than not-found now
  fail with VH102 for every path spelling (previously silently skipped);
  relative directories are absolutized lexically for probing while returned
  paths keep the caller's spelling. The `.vaelenv.ts` evaluation cache now
  carries an evaluator-semantics revision (in its key and manifest), so
  caches written by pre-adapter semantics are invalidated rather than
  served.
