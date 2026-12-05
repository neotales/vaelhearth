# Vaelhearth Prototypes

This is an **orphaned branch** (`prototypes`) with no shared commit history with `dev`. It serves as an isolated scratchpad for exploratory spikes before code graduates into `dev` milestones.

## Planned Experiments

- **Embedded VaelJS Host APIs (`vaeljs-lite-core` vs `vaeljs-core`):**
  - Prototype a minimal `HostModule` registration hook for `vaeljs-lite-core` (QuickJS-NG) so Vaelhearth can register custom `vael:*` modules without pulling `node:*`, `npm:`, or V8/Tokio into the default build.
  - Evaluate escalation points where `vaeljs-core` (V8) may be warranted (parallel async I/O, timers, V8-only modules).
- **Entry Point & Caching Ergonomics (`.vaelenv.ts` / `vaelenv.ts`):**
  - Compare `export default defineEnv({...})` vs top-level `task()` / `job()` registration helpers.
  - Test serializing declarative metadata into static YAML/JSON/TOML caches for fast read-only CLI commands and multi-tool interop (`.vaelenv`).
- **Custom `vael:*` Module Surfaces:**
  - `vael:tasks` & `vael:hearth` — DAG tasks, ordered jobs, env/dotenv resolution.
  - `vael:tools` — declarative tool requirements + imperative in-task installs backed by `rs-ospm`.
  - `vael:vaults` — synchronous `nv://` secret lookups backed by `rs-vaults` with automatic redaction.
  - `vael:inventory` — host/tag lookup bridging into `vael:ssh` (`connectSync` / helper wrappers).
  - `vael:cron` — schedule declaration and cron expression parsing/next-tick calculation.
- **Inline YAML `use: vaeljs` Task Spikes:**
  - Validate executing inline TypeScript/JavaScript `run:` blocks inside `vaelenv.yaml` tasks and job steps.

> **Note:** Prototypes here are exploratory and throwaway; production implementations belong on `dev` following [`docs/PLAN.md`](../dev/docs/PLAN.md) milestones.
