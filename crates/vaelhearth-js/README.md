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
