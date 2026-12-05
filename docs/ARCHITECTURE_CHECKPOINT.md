# Engine Architecture Checkpoint (Milestone 6)

## Scope Evaluated
- Synchronous and async host module surface across Milestones 1–6:
  - `vael:hearth`, `vael:tasks`, `vael:tools`, `vael:vaults`, `vael:inventory`, `vael:cron`
  - Built-in standard modules (`vael:fs`, `vael:exec`, `vael:template`, `vael:ssh`, `vael:ansi`, `vael:assert`, `vael:fmt`, `vael:os`, `vael:path`, `vael:strings`, `vael:uuid`)
- Real workloads tested:
  - TypeScript config evaluation (`.vaelenv.ts`) with static SHA-256 cache invalidation
  - Concurrent tool archive verification & receipted installation via `rs-ospm`
  - Encrypted vault CRUD & redaction via `rs-vaults` (`age-json` and `age-sqlite`)
  - Live SSH + SFTP remote execution & file transfers against containerized OpenSSH servers (`vael:inventory` + `vael:ssh`)
  - POSIX cron parsing, UTC next-run calculation, and daemonless foreground/OS scheduler integration (`vael:cron` + `vh schedule`)

## Decision: Retain Lite Engine (`rquickjs` + `vaeljs-module-policy`) as Default
1. All Vaelhearth workloads are finite configuration evaluations, DAG task handlers, host bridge calls (`rs-ospm`, `rs-vaults`, `neotales-ssh`), and bounded schedule ticks. None require long-lived V8 isolates, Node compatibility layers, or WebAssembly workers.
2. Binary size, cold-start latency (~2–5ms per CLI invocation), memory safety (`#![forbid(unsafe_code)]`), and offline/static compilation on Linux/macOS/Windows x86_64/aarch64 remain significantly lighter without `v8` C++ build dependencies.
3. All host extensions are encapsulated behind `HostModule` (`crates/vaelhearth-js/src/host.rs`) and bridge traits (`ToolHostBridge`, `VaultHostBridge`, `InventoryHostBridge`), leaving an optional V8 feature gate clean if future plugins ever require full Node/NPM compat.
