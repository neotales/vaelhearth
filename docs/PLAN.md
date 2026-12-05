# Vaelhearth Architecture & Work Plan

## 1. Vision, Naming & Design Principles

**Vaelhearth** is a portable developer environment manager, task/job runner, tool provisioner, and secret-aware automation CLI (**`vhearth`** canonical binary, **`vh`** short alias). It evolves the architecture and safety guarantees of **`neoenv`** (`nenv`) while replacing ad-hoc built-in task types and brittle shell wrappers with an embedded **VaelJS** runtime (`vaeljs-lite-core` first, with `vaeljs-core` V8 as an explicit escalation path).

### Identity & Environment Conventions

- **Product & Binaries:** Product name `Vaelhearth`; canonical binary `vhearth` with short alias `vh` (avoiding `venv` and `vbox` collisions).
- **Toolchain & License:** Rust Edition 2024, MSRV `1.100.0` (matching `vaeljs` and `neotales-*` crates), MIT licensed, local-first, zero hosted authentication, daemon-free by default.
- **Environment Variable Prefix:** `VAELHEARTH_*` (with XDG Base Directory fallbacks):
  - `VAELHEARTH_PROJECT` — explicit project path when none is passed on the CLI
  - `VAELHEARTH_CONTEXT` — active context below `--context`
  - `VAELHEARTH_CONFIG_HOME` — config root (fallback `$XDG_CONFIG_HOME`, then `~/.config`)
  - `VAELHEARTH_DATA_HOME` — installed tools, receipts, module cache (fallback `$XDG_DATA_HOME`, then `~/.local/share`)
  - `VAELHEARTH_CACHE_HOME` — download & `.vaelenv.ts` static evaluation cache (fallback `$XDG_CACHE_HOME`, then `~/.cache`)
  - `VAELHEARTH_STATE_HOME` — persistent coordination locks & trust state (fallback `$XDG_STATE_HOME`, then `~/.local/state`)

### Safety & Determinism Invariants (Inherited from `neoenv`)

1. **Configuration is data until authorized:** Loading/validating a config file never executes arbitrary code or network fetches without explicit invocation or trust grants.
2. **No silent inert keys:** Every recognized key is backed by implemented behavior, or refused by name with a clear validation diagnostic. Unknown fields fail closed.
3. **Provenance tracking (`SourceSpan`):** Every resolved environment variable, `PATH` operation, dotenv import, tool pin, task, job, and schedule carries the exact source file/line span it came from.
4. **Secret redaction by default:** Explicit secret bindings (e.g., `nv://` vault references or `secret: true`) and name-heuristic matches (`*TOKEN*`, `*SECRET*`, `*PASSWORD*`, `*KEY*`) are redacted in `inspect`, diagnostics, and logs; error messages never leak secret payloads.
5. **Stable CLI contracts:**
   - `--format text` is byte-stable between TTY and pipe (no unrequested ANSI spinners/progress redraws; `NO_COLOR`-safe).
   - `--format json` emits pure JSON backed by versioned schemas under `docs/schemas/`.
   - Stable exit codes: `0` success, `2` usage, `3` validation, `4` not found, `5` trust/policy refusal, `6` tool/runtime failure, `70` internal error.

---

## 2. Target Workspace & Crate Architecture

```text
vaelhearth/
├── Cargo.toml
├── apps/
│   └── vhearth/                  # CLI binary crate (binaries: `vhearth` and `vh`)
├── crates/
│   ├── vaelhearth-core/          # Domain model, diagnostics, SourceSpan, DAG & job planning, predicates
│   ├── vaelhearth-config/        # .vaelenv, YAML, JSON/JSONC, TOML & .vaelenv.ts config bridge + static cache
│   ├── vaelhearth-policy/        # Capability grants, per-host inventory trust, secret redaction policy
│   ├── vaelhearth-js/            # Embedded VaelJS host integration + vael:{hearth,tasks,tools,vaults,inventory,cron}
│   ├── vaelhearth-runtime/       # Discovery, env/dotenv resolution, exec/script runners, DAG scheduler, process trees
│   ├── vaelhearth-tools/         # Tool & runtime lifecycle wrapping submodules/rs-ospm + vaelenv.lock
│   └── vaelhearth-vaults/        # Vault registry & nv:// secret resolution wrapping submodules/rs-vaults
├── submodules/
│   ├── rs-ospm/                  # Git submodule: git@github.com:neotales/rs-ospm.git (branch: dev)
│   └── rs-vaults/                # Git submodule: git@github.com:neotales/rs-vaults.git (branch: dev)
├── docs/
│   ├── PLAN.md                   # This architecture & roadmap plan
│   └── schemas/                  # Versioned JSON contracts (diagnostic-v1, validation-v1, inspection-v1, workspace-list-v1)
├── fixtures/                     # Cross-format conformance fixtures
└── eng/                          # Validation gate (validate.sh), submodule version checks, MSRV & artifact checks
```

### External `neotales-*` Crates (Pinned Alphas)

| Crate | Pinned Version | Role in Vaelhearth |
| --- | --- | --- |
| `neotales-env` | `=0.0.0-alpha.1` | Env interpolation (`expand_with`), PATH composition, reversible shell activation diffs |
| `neotales-dotenv` | `=0.0.0-alpha.1` | Pure dotenv & `.vaelenv` document parsing/editing (no implicit I/O or key policy) |
| `neotales-args` | `=0.0.0-alpha.1` | Shell-free argument splitting, joining, and building |
| `neotales-exec` | `=0.0.0-alpha.2` | Owned argv-only command & pipeline execution |
| `neotales-exec-script` | `=0.0.0-alpha.2` | Portable command graphs (`\|`, `&&`, `\|\|`, `;`, redirections) with gotmpl/sprig/env/dotenv |
| `neotales-run-script` | `=0.0.0-alpha.2` | Explicit script-runtime command builders (bash, sh, python, go, node, pwsh, etc.) |
| `neotales-gotmpl` / `neotales-sprig` | `=0.0.0-alpha.1` | Deterministic Go `text/template` + Sprig helpers (shared with `vael:template`) |
| `neotales-resilience` / `neotales-retry` | `=0.0.0-alpha.1` | Timeouts, retry/backoff policies (also shared with `rs-vaults`) |
| `vaeljs-lite-core` | `=0.0.0-alpha.4` (+ host-module hook) | Default embedded QuickJS-NG + erasable TS runtime |

*(Note: `vaeljs-lite-core` will be referenced via path/git during Milestone 0/1 while its embedder host-module hook is prototyped and upstreamed to `neotales/vaeljs`, then pinned to the released crate version.)*

---

## 3. Configuration, Entry Points & Static Caching Design

### Discovery Precedence (Highest to Lowest)

1. **Scripted TypeScript / JavaScript entry points:**
   - `vaelenv.ts`, `.vaelenv.ts` (plus optional `.vaelenv.mts` / `vaelenv.mts`, `.vaelenv.js` / `vaelenv.js`)
2. **Structured declarative manifests:**
   - `vaelenv.yaml`, `vaelenv.yml`, `.vaelenv.yaml`, `.vaelenv.yml`
   - `vaelenv.toml`, `.vaelenv.toml`
   - `vaelenv.json`, `vaelenv.jsonc`, `.vaelenv.json`, `.vaelenv.jsonc`
3. **Portable line-oriented env manifest (multi-tool interoperable):**
   - `.vaelenv` — strict `KEY=VALUE` + continuation syntax (via `neotales-dotenv` / `neoenv` `.neoenv` semantics) usable directly by `vrun`, shells, direnv-style shims, and external tools without a JS engine.

### Composition & Override Order

1. User-level config (`$VAELHEARTH_CONFIG_HOME/vaelhearth/config.{yaml,toml,json}`)
2. Project config (highest-precedence recognized entry point in the discovered project root)
3. Gitignored project-local private overlay (`.vaelenv.local.{yaml,toml,json,.vaelenv}` — strictly bounded inside the project root; symlink escape refused)
4. Task/job-level `dotenv` and `env`
5. CLI overrides (`-E/--dotenv <path>` then `-e/--env KEY=VALUE`), applied **after** `PATH` composition and tool activation so `--env PATH=...` always wins.

Every `dotenv:` and `path:` entry supports `EntryFilter` (`os` with platform aliases `linux`/`macos`/`darwin`/`osx`/`windows` and `contexts` scoped to `default` when absent).

### Caching `.vaelenv.ts` to Static YAML / JSON / TOML

Running a TS config should not require re-evaluating TypeScript for read-only metadata operations (`inspect`, `validate`, `task list`, `shell activate`) or force external tools (`vrun`, `vcask`, IDE plugins) to embed QuickJS:

- **Two-phase `.vaelenv.ts` evaluation model:**
  1. **Declarative phase:** Evaluating `.vaelenv.ts` produces a serializable `ProjectManifest` (`env`, `dotenv`, `path`, `tools`, `tasks` metadata/edges/parameters/outputs/predicates, `jobs` step graph, `inventory`, `schedules`, `workspace`) alongside an in-memory registry of JS task/step handler callbacks.
  2. **Static cache artifact:** The serialized `ProjectManifest` is written to `$VAELHEARTH_CACHE_HOME/eval/<cache-key>.json`, keyed by:
     - SHA-256 of the entry file + transitive local module imports
     - Target OS/arch (`std::env::consts::{OS, ARCH}`)
     - Active `--context`
     - Format schema version
  - Cache hits skip QuickJS startup for pure metadata commands (`validate`, `inspect`, `task list`, `job list`, `shell activate`).
- **Explicit export for multi-tool reuse (`vh export`):**
  - `vh export --format yaml|json|toml|dotenv [--out <path>]` renders the resolved declarative manifest into a static `vaelenv.yaml` / `vaelenv.json` / `vaelenv.toml` / `.vaelenv` snapshot so other tools can consume `.vaelenv.ts` environments directly.

---

## 4. Embedded VaelJS Architecture & `vael:*` Module Strategy

### Engine Selection: `vaeljs-lite-core` First, `vaeljs-core` (V8) When Needed

- **Default engine (`vaeljs-lite-core`):** QuickJS-NG via `rquickjs 0.15.0` with erasable TypeScript stripping (`deno_ast`) and **zero Tokio / Hyper / V8** overhead, keeping `vh` startup fast and binary size small.
- **Strict `vael:*`-only initial surface:** Build `vaeljs-lite-core` with `default-features = false` and explicitly opt in **only** to `typescript` and `vael-*` features:
  - `vael-ansi`, `vael-archive`, `vael-assert`, `vael-chars`, `vael-console`, `vael-crypto`, `vael-exec`, `vael-fetch`, `vael-fmt`, `vael-fs`, `vael-os`, `vael-path`, `vael-slices`, `vael-ssh`, `vael-strings`, `vael-template`, `vael-test`, `vael-uuid`.
  - Keep `node-compat`, `remote`, and `npm` disabled by default (opt-in later via feature flags or explicit project policy if needed).

### Required Upstream Extension in `vaeljs-lite-core`

Inspection of `vaeljs-lite-core 0.0.0-alpha.4` shows that `Runtime` currently encapsulates `rquickjs::Context` and exposes no public registration hook for embedders to attach new `vael:*` modules.

- **Milestone 0 prototype target:** Design and upstream a small `HostModule` extension hook on `vaeljs-lite-core` (`RuntimeOptions::with_host_module(...)` / `HostModule` trait) that:
  1. Registers canonical `vael:<name>` specifiers into `FileResolver` / `FileLoader` (disallowing bare-name shadowing).
  2. Installs frozen module exports onto `VaelState` and includes them in `Vael.getBuiltInModulesList()` / `Vael.getBuiltInModule(specifier)`.
  3. Propagates embedder context state cleanly without leaking `rquickjs` internals unnecessarily across crates.
- Mirror the same `HostModule` abstraction in `vaeljs-core` (V8) if V8 escalation is triggered.

### New Vaelhearth-Owned `vael:*` Modules

| Module | Purpose | Phase |
| --- | --- | --- |
| `vael:hearth` | `defineEnv()`, project root, active context, env/dotenv inspection & mutation within task scope, `registerSecret()` for redaction | M0 / M1 |
| `vael:tasks` | `task()`, `job()`, `step()`, `runTask()`, `runJob()`, `getInput()`, `setOutput()`, `getOutput()` | M0 / M1 |
| `vael:tools` | Declarative `tools()` / `requireTool()` + imperative `installTool()`, `ensureTool()`, `whichTool()`, `toolPath()`, `listTools()` (capability-gated) | M2 |
| `vael:vaults` | Synchronous host bridge over `rs-vaults`: `get(uri)`, `getMany(uris)`, `set(uri, val)`, `list(prefix)`, `open(uri)` with automatic redaction | M3 |
| `vael:inventory` | `getHost(name)`, `selectHosts(tagOrGroup)`, `listHosts()` bridging directly into `vael:ssh` with per-host trust enforcement | M5 |
| `vael:cron` | Cron expression parsing/next-run computation and schedule declaration helpers (complementing V8's `vael:cron` where needed) | M6 |

### Inline `vaeljs` Tasks in YAML / TOML / JSON

Declarative YAML/TOML/JSON tasks can embed VaelJS directly using `use: vaeljs` (and `uses: vaeljs` alias for `neoenv` parity) without writing custom built-in Rust runners for every protocol:

```yaml
tasks:
  mine:
    use: vaeljs
    run: |
      import { connectSync } from "vael:ssh";
      import { getHost } from "vael:inventory";

      const target = getHost("web-1");
      using conn = connectSync({
        host: target.host,
        port: target.port ?? 22,
        username: target.user,
        knownHosts: target.knownHosts,
        agent: true,
      });
      const out = conn.execSync("systemctl status myapp");
      console.log(out.stdoutText());
```

*(Note on `vael:ssh` API: `vaeljs-lite-core` exports the synchronous `connectSync` / `execSync` / `conn.sftp.*Sync` surface, while `vaeljs-core` V8 exports both async `connect` and `connectSync`. `vael:inventory` can also provide an optional `client(target)` convenience wrapper over `connectSync` so users get ergonomic `import { client } from "vael:inventory"` or direct `vael:ssh` usage.)*

### V8 (`vaeljs-core`) Escalation Criteria

Maintain `vaeljs-lite-core` as the primary engine unless we hit concrete blockers in real usage, at which point an opt-in Cargo feature (`engine-v8` using `vaeljs-core`) or default switch is triggered:

1. **True async I/O concurrency in JS tasks:** Workflows needing parallel `await Promise.all(...)` across non-blocking SSH, HTTP, vault, or DB calls (QuickJS Lite has no Tokio event loop or host timers).
2. **In-JS timer/cron scheduling:** If `vael:cron` needs long-lived JS callbacks with active timers (`setTimeout`/`setInterval` / Tokio intervals).
3. **V8-only `vael:*` standard modules:** When workflows require `vael:db`, `vael:http`, `vael:age`, `vael:redis`, `vael:nats`, `vael:amqp`, or `vael:stdio`.

---

## 5. Parity Matrix with `neoenv`

| Area | `neoenv` (`nenv`) Behavior | Vaelhearth (`vhearth` / `vh`) Plan | Status |
| --- | --- | --- | --- |
| **CLI root & shortcuts** | `init`, `validate`, `inspect`, `exec`/`x`, `run`/`r`, `<task>`, `self init\|use`, `completion` | Full parity on `vhearth` / `vh`; add `export` and `cache` | Complete (M1 / M4) |
| **Config formats** | `neoenv.{yaml,yml,toml}`, `.neoenv` | `.vaelenv.ts`, `vaelenv.ts`, `vaelenv.{yaml,yml,toml,json,jsonc}`, `.vaelenv` | Complete (M1) |
| **Go-compat profile** | `--profile go` compat dialect | **Deliberately dropped** (clean greenfield `vaelenv` v1 schema) | Dropped |
| **Env & dotenv** | `neotales-env` + `neotales-dotenv`, `EntryFilter`, private overlay, redaction, `SourceSpan` | Full parity + `nv://` secret resolution and `.vaelenv` multi-tool compatibility | Complete (M1 / M3) |
| **Tasks** | DAG (`needs`), `before`/`after` hooks, `extends`/templates, `parameters`, `outputs`, closed `if`/`force` predicates, `task list\|help\|plan\|run\|complete` | Full parity + inline `use: vaeljs` & `.vaelenv.ts` JS callbacks | Complete (M1) |
| **Jobs** | Ordered `steps:` (`task` ref or `run`), distinct namespace from `tasks:`, `job list\|help\|plan\|run` | Full parity + `use: vaeljs` steps and `schedule:` support (no inert keys) | M1 done / M6 |
| **Runners** | `exec`, `portable` (`neotales-exec-script`), `render` (gotmpl), explicit script runtimes, local/global task packages | `exec`, `portable`, `vaeljs`, explicit runtimes (`neotales-run-script`). `render` replaced by `vael:template` + `vael:fs` in `vaeljs` | Complete (M1) |
| **Tools & Runtimes** | Custom installer + 9 runtimes, `tool plan\|lock\|verify\|install\|list\|which\|where\|use\|remove\|update\|pin\|unpin\|purge\|cleanup`, `runtime list\|where` | Parity via `submodules/rs-ospm` + `vaelenv.lock` + receipts + imperative `vael:tools` inside tasks + Linux musl fix | Complete (M2) |
| **Secrets / Vaults** | Env/dotenv redaction only (no native vault provider) | Full `submodules/rs-vaults` integration (`nv://`), `vael:vaults`, `vh vault ...`, automatic redaction | Complete (M3) |
| **Shell & Config** | `shell activate <5 shells>`, `config list\|get\|set\|unset`, `context current\|list`, `workspace list` | Full parity + `.vaelenv.ts` static cache & `vh export` | Complete (M1 / M4) |
| **Trust & Remote** | Machine-owned trust store (`trust status\|add\|remove`), pinned commit remote modules (`remote inspect\|fetch\|install\|update\|clear`) | Full parity + capability grants for `vael:tools`, `vael:vaults`, and `vael:inventory` | Complete (M5) |
| **Inventory / SSH / Ship** | `inventory list`; `ssh`, `scp`, `ship` stubbed with "not implemented yet" | Real `inventory:` + `vael:inventory` + `vael:ssh` scripted via `use: vaeljs` (preserving per-host `connect` trust & clear denial messages) | Complete (M5) |
| **Cron / Scheduling** | Inert `Job.Cron` refused in `neoenv` | First-class `schedule:` / `cron:` + `vh schedule` + OS scheduler export (`systemd`/`cron`/`launchd`/Task Scheduler) | Complete (M6) |
| **JSON Schemas** | `diagnostic-v1`, `validation-v1`, `inspection-v1/v2`, `workspace-list-v1` | Checked-in `docs/schemas/*-v1.schema.json` enforced by integration tests | Complete (M1 / M4 / M5 / M6) |

---

## 6. Submodule Improvement Plans (`rs-ospm` & `rs-vaults`)

Both repositories will be mounted as git submodules under `submodules/`:

- `submodules/rs-ospm` → `git@github.com:neotales/rs-ospm.git` (`dev`)
- `submodules/rs-vaults` → `git@github.com:neotales/rs-vaults.git` (`dev`)

### `rs-ospm` Planned Improvements (20 existing crates at `0.0.0-alpha.0`)

1. **High-level facade crate (`neotales-ospm`):** Unified planner/installer orchestrating `neotales-ospm-core`, `archive`, `release`, `github`, `gitlab`, `aqua`, and language tool backends (`cargo-tool`, `go-tool`, `npm`, `pnpm`, `bun`, `deno`, `brew`, `apt-cli`, `pacman-cli`).
2. **Cross-platform default feature boundaries:** Keep `apt-shim` and `pacman-shim` (C ABI bindings) and `e2e` strictly opt-in so Windows, macOS, and standard Linux builds compile cleanly without system C headers.
3. **Receipts, lockfiles, and `--locked` verification:** Atomic staging → SHA-256 verification → receipt write → shim/PATH publication (an install without a receipt stays invisible).
4. **musl vs glibc detection on Linux:** Detect actual libc ABI on Linux hosts (fixing `neoenv`'s Alpine/musl gap) rather than blindly assuming glibc.
5. **Runtime installers & cross-platform shims:** First-class runtime layout & version management (Go, Node, Rust, Python/uv, Deno, Zig, .NET, Odin) and Windows extensionless shim support (reusing `vaelrun-core` patterns where appropriate).

### `rs-vaults` Planned Improvements (15 existing crates at `0.0.0-alpha.0`)

1. **Synchronous host adapter:** Expose a clean blocking API alongside async provider traits so QuickJS (`vael:vaults`) resolves `nv://` secrets cleanly without introducing Tokio into Lite JS execution.
2. **Feature-gated cloud providers:** Default-enable lightweight/local drivers (`age-json`, `age-sqlite`, `keepass`, `local-json`, `os`, `vault` for OpenBao/Vault KV v2); gate heavy cloud SDK drivers (`aws`, `azure`, `gcp`, `infisical`, `vaultwarden`) behind Cargo features.
3. **Zeroization & redaction hooks:** Return `Zeroizing<String>` / `SecretString` wrappers that automatically register resolved plaintext values with `vaelhearth-policy`'s runtime redactor.
4. **Batch resolution (`get_many`) & safe diagnostics:** Resolve multiple `nv://` references per task/env load efficiently, ensuring provider errors never echo secret material.

---

## 7. Phased Milestone Roadmap

### Milestone 0 — Repository Bootstrap & API Prototyping (`prototypes` branch) — **Complete**
- Initialize `dev` (`README.md`, `LICENSE.md`, `docs/PLAN.md`) and orphaned `prototypes` branch.
- Prototype the `HostModule` extension trait in `vaeljs-lite-core` so embedders can register custom `vael:*` modules (`vael:hearth`, `vael:tasks`, `vael:tools`, `vael:vaults`).
- Experiment on `prototypes` with `.vaelenv.ts` ergonomics (`export default defineEnv({...})` vs top-level registration helpers) and static JSON/YAML/TOML cache generation.
- Validate inline `use: vaeljs` YAML task execution with `vael:ssh`.

### Milestone 1 — First Working Milestone: Project Setup, Env/Dotenv, Tasks & Jobs — **Complete**
**Goal:** Deliver a usable `vhearth` / `vh` CLI supporting project discovery, env/dotenv resolution, DAG tasks, ordered jobs, and embedded VaelJS (`vael:*`-only).
- Scaffold the Rust workspace (`apps/vhearth`, `vaelhearth-{core,config,policy,js,runtime}`).
- Implement config loading & normalization for `.vaelenv`, `vaelenv.{yaml,yml,toml,json,jsonc}`, and `.vaelenv.ts` / `vaelenv.ts`, with `SourceSpan` provenance, `EntryFilter`, and bounded `.vaelenv.local.*` overlays.
- Implement env & dotenv pipeline via `neotales-env` + `neotales-dotenv` (`-E/--dotenv`, `-e/--env`, redaction).
- Implement Task DAG (`needs`, `before`/`after`, `extends`/templates, `parameters`, `outputs`, closed `if`/`force` predicates) and Job ordered step pipelines (`jobs:`), keeping `tasks:` and `jobs:` distinct namespaces.
- Implement runners: `exec` / `portable` (`neotales-exec` + `neotales-exec-script`), `vaeljs` (`vaeljs-lite-core` with `vael:*`-only modules + `vael:hearth` + `vael:tasks`), and explicit script runtimes (`neotales-run-script`).
- Ship CLI commands: `init`, `validate`, `inspect`, `exec`/`x`, `run`/`r`, `<task>`, `task {list,help,plan,run,complete}`, `job {list,help,plan,run}`, `context {current,list}`, `self init`, `completion`.
- Check in `diagnostic-v1`, `validation-v1`, `inspection-v1` JSON schemas + full unit/integration test suite (including process-tree cancellation).
- **Exit Criteria:** Users can initialize, validate, inspect, plan, and run DAG tasks, ordered jobs, and inline `use: vaeljs` scripts (including `vael:ssh` imports) with `.vaelenv.ts`, `vaelenv.yaml`, `.vaelenv`, and `.env` files.

### Milestone 2 — Tools & Runtimes (`submodules/rs-ospm` + `vael:tools`) — **Complete**
- Add `submodules/rs-ospm` and `crates/vaelhearth-tools`.
- Implement declarative `tools:` section, `vaelenv.lock`, SHA-256 verification, atomic receipt-based installs, and `vh tool {plan,lock,verify,install,list,which,where,use,remove,update,pin,unpin,purge,cleanup}` + `vh runtime {list,where}` + `vh self use`.
- Implement `vael:tools` JS API for imperative in-task tool installation (`installTool`, `ensureTool`, `whichTool`, `toolPath`), gated by capability policy.
- Upstream improvements into `rs-ospm` (Linux glibc/musl libc detection and `target_triple_hint()`).

### Milestone 3 — Secrets & Vaults (`submodules/rs-vaults` + `vael:vaults`) — **Complete**
- Add `submodules/rs-vaults` and `crates/vaelhearth-vaults` (`age-json` and `age-sqlite` backends).
- Support `nv://` secret references inside `env:` and task/job scopes, with automatic redaction across `inspect`, diagnostics, and captured output.
- Implement `vael:vaults` JS API (`get`, `getMany`, `set`, `remove`, `list`, `vaults`) and `vh vault {list,status,keys,get,set,remove}` commands (masked by default unless `--reveal`).
- Upstream improvements into `rs-vaults` (`Registry::contains`, `vault_names`, `get_many_uris`).

### Milestone 4 — Shell Activation, Config, Workspaces & `.vaelenv.ts` Caching — **Complete**
- Implement `vh shell activate <bash|zsh|fish|powershell|nushell>` (`--deactivate` reversible shell diffs) via `neotales-env`.
- Implement `vh config {list,get,set,unset}` for global and project TOML config management.
- Implement multi-project `workspace:` glob expansion + `vh workspace list` (`workspace-list-v1.schema.json`).
- Implement content-addressed `.vaelenv.ts` declarative caching (`$VAELHEARTH_CACHE_HOME/eval/`), `vh export --kind yaml|json|toml|dotenv`, `vh cache {status,clear}`, and `eng/{check-submodules,validate}.sh` gates.

### Milestone 5 — Trust Policy, Inventory + SSH Bridge, & Remote Modules
- Implement machine-owned trust store (`vh trust {status,add,remove}`) and capability enforcement (`network`, `fs-write`, `tool-install`, `vault-read`, `ssh-connect`, `remote-exec`).
- Implement `inventory:` host/group/`@tag` declarations + `vh inventory list` + `vael:inventory` bridge into `vael:ssh` with per-host `connect` capability grants and precise denial messages (distinguishing ungranted inventory vs newly added ungranted host).
- Implement content-addressed, commit-pinned remote module/package cache (`vh remote {inspect,fetch,install,update,clear}`).

### Milestone 6 — Cron & Scheduled Execution (`vael:cron` + `vh schedule`)
- Add first-class `schedule:` / `cron:` definitions on jobs and tasks (validated strictly; never inert).
- Implement `vh schedule {list,validate,next,run}` (foreground schedule runner) and `vh schedule export --target systemd|cron|launchd|taskscheduler` so Vaelhearth remains daemon-free while enabling scheduled automation locally and on servers.
- Implement `vael:cron` helpers for JS/TS schedules.
- **Engine Architecture Checkpoint:** Evaluate Lite (`vaeljs-lite-core`) vs V8 (`vaeljs-core`) against real async/cron/SSH/vault workloads and enable `engine-v8` if justified by the criteria in Section 4.

### Milestone 7 — Cross-Platform Hardening, CI & Release Engineering (Complete)
- 6-target CI & release pipeline (`.github/workflows/ci.yml`, `.github/workflows/release.yml`) for `linux`, `macos`, `windows` × `x86_64`, `aarch64` running workspace tests, live E2E checks, and releasing `SHA256SUMS`.
- Verification harnesses (`eng/validate.sh`, `eng/validate-e2e.sh`, `eng/check-submodules.sh`), installers (`eng/install.sh`, `eng/install.ps1`), and `vaelcask` packaging (`packaging/vaelcask/vhearth.toml`) shipping `vhearth` + `vh`.

---

## 8. Open Decisions to Validate on `prototypes`

1. **`.vaelenv.ts` authoring API:** Default-export declarative object (`export default defineEnv({...})`) vs top-level imperative registration (`task(...)`, `job(...)`), or supporting both cleanly while keeping static caching deterministic.
2. **`vael:ssh` ergonomics:** Keep raw `connectSync` from `vael:ssh` as the canonical call, and test whether `vael:inventory`'s `client("host")` wrapper covers the `import { client } from "vael:..."` ergonomics cleanly without inventing a duplicate SSH implementation.
3. **`vaeljs-lite-core` `HostModule` boundary:** Exact Rust trait signature for registering custom `vael:*` modules so both `vaeljs-lite-core` and `vaeljs-core` can adopt it cleanly without exposing raw `rquickjs` / `deno_core` lifetimes to Vaelhearth.
4. **`.vaelenv` dual-use behavior:** Confirm exact subset rules so `.vaelenv` stays 100% parseable by `neotales-dotenv`, `vrun`, and POSIX shell sourcing while supporting `vh` provenance and validation.
5. **Dual binary packaging (`vhearth` + `vh`):** Decide between two `[[bin]]` targets in `apps/vhearth/Cargo.toml` vs hardlink/symlink alias in `vaelcask` release archives.
