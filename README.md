# Vaelhearth

Portable developer environment, task/job runner, tool manager, and secret-aware automation CLI (**`vhearth`** / **`vh`**), inspired by `neoenv` and extensible via embedded **VaelJS**.

By [NeoTales](https://github.com/neotales) and [x0craft](https://github.com/x0craft).

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/vaelhearth)

> **Status:** Milestones 0–7 implemented on `dev`. See [`docs/PLAN.md`](docs/PLAN.md) for the full architecture, `neoenv` parity matrix, and milestone roadmap, and [`docs/ARCHITECTURE_CHECKPOINT.md`](docs/ARCHITECTURE_CHECKPOINT.md) for runtime/architecture decisions. Exploratory API spikes live on the orphaned `prototypes` branch.

## Core Pillars

- **Portable Dev Envs & Entry Points:** `.vaelenv`, `.vaelenv.ts`, and `vaelenv.ts` as primary entry points, alongside declarative YAML, JSON/JSONC, and TOML manifests (which also double as a static cache and interop format for other tools).
- **Tasks & Jobs with Embedded VaelJS:** DAG tasks and ordered-step jobs with `exec`/`portable` execution (`neotales-exec`, `neotales-exec-script`) and scripted JavaScript/TypeScript tasks (`use: vaeljs`) backed by `vaeljs-lite-core` (QuickJS-NG, erasable TypeScript, starting strictly with `vael:*` built-in modules, with `vaeljs-core` V8 as an opt-in escalation path).
- **Tools & Runtimes (`rs-ospm`):** Declarative required-tool sections with lockfiles (`vaelenv.lock`) and receipt-based installs, plus capability-gated imperative tool installation inside tasks via `vael:tools`.
- **Secrets & Vaults (`rs-vaults`):** Provider-neutral `nv://` secret resolution, automatic redaction in `inspect` and diagnostics, and `vael:vaults` JS APIs.
- **Ops & Scheduling:** Scripted SSH/SFTP over `vael:ssh` + `vael:inventory` (replacing specialized built-in SSH/SCP task types) and planned cron/schedule support (`vh schedule`, `vael:cron`) while remaining daemon-free by default.

## Preview: Entry Points & Inline `vaeljs` Tasks

### Declarative YAML (`vaelenv.yaml`) with inline VaelJS

```yaml
format_version: 1

env:
  APP_ENV: development
  API_URL: https://$HOST:$PORT

dotenv:
  - path: .env.local
    required: false

tools:
  - id: ripgrep
    version: "14.1.0"

tasks:
  mine:
    description: Run an inline VaelJS script using vael:* modules
    use: vaeljs
    run: |
      import { connectSync } from "vael:ssh";
      import { getHost } from "vael:inventory";

      const target = getHost("app-1");
      using conn = connectSync({
        host: target.host,
        port: target.port,
        username: target.user,
        knownHosts: target.knownHosts,
        agent: true,
      });
      const res = conn.execSync("uname -a");
      console.log(res.stdoutText().trim());
```

### TypeScript Entry Point (`.vaelenv.ts` / `vaelenv.ts`)

```ts
import { defineConfig } from "vael:hearth";
import { ensureTool } from "vael:tools";
import { get as getSecret } from "vael:vaults";

export default defineConfig({
  env: {
    APP_ENV: "development",
  },
  dotenv: [".env", { path: ".env.local", required: false }],
  tools: [
    { id: "ripgrep", version: "14.1.0" },
  ],
  tasks: {
    check: {
      description: "Ensure tooling and verify environment",
      run() {
        ensureTool("ripgrep");
        const token = getSecret("nv://local/dev/api-token");
        console.log("token loaded:", token.length > 0);
      },
    },
  },
});
```

### Line-Oriented Multi-Tool Env (`.vaelenv`)

```dotenv
APP_ENV=development
HOST=localhost
PORT=8080
```

## Workspace Crates & Documentation

- **JavaScript / TypeScript API Docs (`vael:*` authored in this repo):** [`docs/js-api/README.md`](docs/js-api/README.md) (`vael:hearth`, `vael:tasks`, `vael:tools`, `vael:ospm`, `vael:vaults`, `vael:inventory`, `vael:cron`, `vael:exec.shellSync`)
- **Tooling & Vaults Guides:** [`docs/tools.md`](docs/tools.md) (declarative tools vs `vael:ospm` package managers & supported backends) and [`docs/vaults.md`](docs/vaults.md) (supported `age-*` vault drivers, `nv://` URIs, redaction, and `rs-vaults` roadmap)
- **TypeScript IntelliSense, External Modules & VS Code Roadmap:** [`docs/ide-setup.md`](docs/ide-setup.md) (`vh types`, `tsconfig.json`, opt-in `npm:`/`gh:`, and `node:*` policy), [`examples/ts-intellisense/`](examples/ts-intellisense/README.md), and [`docs/TODO.md`](docs/TODO.md) (planned VS Code / OpenVSX extension for VS Code & forks)
- **Shared Module Crates (reusable for `vaelflow` & other VaelJS hosts):**
  - [`crates/vael-mod-ospm`](crates/vael-mod-ospm/README.md) — `vael:tools` & `vael:ospm` host modules (`ToolHostBridge`, `OspmHostBridge`)
  - [`crates/vael-mod-tasks`](crates/vael-mod-tasks/README.md) — `vael:tasks` host module & JS task/job parsers
  - [`crates/vael-mod-vaults`](crates/vael-mod-vaults/README.md) — `vael:vaults` host module & `VaultHostBridge`
- **Core & CLI Crates:**
  - [`apps/vhearth`](apps/vhearth/README.md) — `vhearth` / `vh` CLI
  - [`crates/vaelhearth-core`](crates/vaelhearth-core/README.md), [`crates/vaelhearth-policy`](crates/vaelhearth-policy/README.md), [`crates/vaelhearth-config`](crates/vaelhearth-config/README.md), [`crates/vaelhearth-js`](crates/vaelhearth-js/README.md), [`crates/vaelhearth-runtime`](crates/vaelhearth-runtime/README.md), [`crates/vaelhearth-tools`](crates/vaelhearth-tools/README.md), [`crates/vaelhearth-vaults`](crates/vaelhearth-vaults/README.md)

## Branches

- `dev` — Main development branch containing the project architecture plan, workspace crates, and milestone deliveries.
- `prototypes` — Orphaned branch for isolated experiments with `vaeljs-lite-core` host modules, `.vaelenv.ts` authoring/caching ergonomics, and `vael:tasks` / `vael:tools` / `vael:vaults` API shapes.

## Roadmap

See [`docs/PLAN.md`](docs/PLAN.md) for the complete technical plan:

- **Milestone 0 (Complete):** Repository bootstrap & `prototypes` API spikes (`vaeljs-lite-core` `HostModule` hook, `.vaelenv.ts` ergonomics).
- **Milestone 1 (Complete):** Project setup, `.vaelenv` / YAML / JSON / TOML / `.vaelenv.ts` loading, `neotales-env` + `neotales-dotenv`, DAG tasks, ordered jobs, and `use: vaeljs` execution.
- **Milestone 2 (Complete):** Tools & runtimes (`submodules/rs-ospm`, lockfiles, `vael:tools`).
- **Milestone 3 (Complete):** Secrets & vaults (`submodules/rs-vaults`, `nv://`, redaction, `vael:vaults`).
- **Milestone 4 (Complete):** Shell activation, `vh config`, workspaces, and `.vaelenv.ts` static caching / `vh export`.
- **Milestone 5 (Complete):** Trust policy, `inventory:` + `vael:inventory` / `vael:ssh` bridge, and pinned remote modules.
- **Milestone 6 (Complete):** Cron & scheduled execution (`vh schedule`, `vael:cron`) and Lite vs V8 checkpoint.
- **Milestone 7 (Complete):** 6-target cross-platform CI/release workflows, installers (`eng/install.sh`, `eng/install.ps1`), `vaelcask` packaging, and E2E verification (`vhearth` & `vh`).

## Licence

[MIT](LICENSE.md). See [`LICENSE.md`](LICENSE.md).
