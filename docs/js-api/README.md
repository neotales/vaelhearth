# Vaelhearth JavaScript / TypeScript API Reference

This directory documents **only** the JavaScript/TypeScript `vael:*` APIs implemented in this repository for `.vaelenv.ts`, `vaelenv.ts`, and `use: vaeljs` tasks (upstream `vaeljs` standard modules such as `vael:fs`, `vael:ssh`, and `vael:template` are documented by `vaeljs`). See also the architecture guides for [Tools & Package Managers](../tools.md) and [Secret Vaults](../vaults.md).

## Authored Modules

| Module | Specifier | Backed By | Documentation |
| --- | --- | --- | --- |
| Project & Environment | `vael:hearth` | `vaelhearth-js` | [vael-hearth.md](vael-hearth.md) |
| Tasks, Jobs & Outputs | `vael:tasks` | `vael-mod-tasks` | [vael-tasks.md](vael-tasks.md) |
| Tool Provisioning (OSPM) | `vael:tools` | `vael-mod-ospm` | [vael-tools.md](vael-tools.md) |
| Package Manager Registry (OSPM) | `vael:ospm` | `vael-mod-ospm` | [vael-ospm.md](vael-ospm.md) |
| Secret Vaults | `vael:vaults` | `vael-mod-vaults` | [vael-vaults.md](vael-vaults.md) |
| SSH Inventory Bridge | `vael:inventory` | `vaelhearth-js` | [vael-inventory.md](vael-inventory.md) |
| Cron & Schedules | `vael:cron` | `vaelhearth-js` | [vael-cron.md](vael-cron.md) |

## Entry Point Authoring (`vaelenv.ts` / `.vaelenv.ts`)

Top-level files can declare project metadata via `defineConfig(...)` (exported as default or called for side effects) alongside top-level `task(...)`, `job(...)`, and `requireTool(...)` calls:

```ts
import { defineConfig, env, context } from "vael:hearth";
import { task, job, getOutput } from "vael:tasks";

defineConfig({
  env: { APP_MODE: "dev" },
  dotenv: [".env"],
});

task("build", {
  description: "Build target",
  run(ctx) {
    return {
      artifact: `app-${ctx.env.APP_MODE}-${ctx.context}`,
    };
  },
});

job("ci", {
  steps: [
    "build",
    {
      id: "summary",
      run(ctx) {
        return { verified: ctx.outputs.build.artifact };
      },
    },
  ],
});
```

## Task & Step `run()` Return & Context Contract

JS `run(ctx)` (or 0-argument `run()`) callbacks on both `task(...)` and inline job steps receive a [`TaskContext`](vael-tasks.md#taskcontext-ctx) with `outputs`, `env` (isolated per step/task), `state` (persistent desired-state store scoped by `workflow/task` or `workflow/job/task` for `state: true` DSC tasks), `matrix`, `outcomes`, `success`, `failure`, `cwd`, `projectRoot`, `inputs`, `args`, `context`, current task/step `meta`, and explicit propagation helpers (`exportEnv`, `addPath`, `addMask`, `setOutput`). Handlers support sync or `async` execution and accept any of these return shapes:

- `void` (`undefined` / `null`) or `Promise<void>`: succeeds without setting extra outputs.
- Plain `object` or `Promise<object>`: succeeds and merges own enumerable properties (skipping `undefined`) into task/step outputs, accessible to downstream tasks via `getOutput(taskName, key)` and `outputs.<task>.<key>` conditions. Strings, booleans, and numbers are stored directly; arrays/objects/null are JSON-serialized.
- `Error` (or any value with `is_error`) or `Promise<Error>`: fails cleanly with `VH607` (and still triggers downstream `if: "always"` / `if: "failure"` recovery steps). Throwing inside `run()` or rejecting an `async` `run()` also fails with `VH607`.
- `vael:results` `Result` (`ok(value)` / `fail(error)` or `Promise<Result>`): `ok(...)` unwraps `value` (`void` or outputs `object`); `fail(...)` fails cleanly with `VH607` formatting any embedded `Error`/`TaggedError`/`code`.
- Any other return type (number, string, array, function): fails with `VH607`.

## Repo Extension to `vael:exec`: `shellSync`

In addition to `vaeljs`'s upstream `vael:exec` helpers (`execSync`, `runSync`, `whichSync`, `whichAllSync`), Vaelhearth adds:

### `shellSync(script: string, opts?: ShellSyncOptions): ShellSyncResult`

Executes a portable `.vrun` script string or `.vrun` file path in-process using `neotales-exec-script` — without requiring external `bash`, `pwsh`, or `nu`. Built-in directives (`export`, `unset`, `dotenv`, `cd`, `pwd`, `cwd`, `pushd`, `popd`, `exit`) and fallback utilities (`echo`, `cat`, `print`, `printf`, `which`) run even when `PATH` is empty.

**Options (`ShellSyncOptions`):**
- `cwd?: string`: working directory resolved relative to the active task root (defaults to task `cwd` / project root).
- `env?: Record<string, string>`: additional environment overrides merged onto the active task environment.
- `args?: string[]`: positional arguments exposed as `$1`, `$2`, ...
- `failFast?: boolean`: stop on first failing top-level statement (default `true`).

- **Returns (`ShellSyncResult`):**
  - `code: number`
  - `success: boolean` (`code === 0`)
  - `stdout: Uint8Array`
  - `stderr: Uint8Array`
  - `text(): string`
  - `stderrText(): string`

## External Modules (`npm:` / `gh:` / `github:`) & `node:*` Policy

- **TypeScript IntelliSense (zero extensions):** Run `vh init --kind ts` or `vh types init` (or `vh types > types/vaelhearth.d.ts`), and see [`docs/ide-setup.md`](../ide-setup.md) and [`examples/ts-intellisense/`](../../examples/ts-intellisense/README.md). Planned official VS Code / OpenVSX integration is tracked in [`docs/TODO.md`](../TODO.md).
- **Opt-in `npm:` & `gh:`/`github:` modules:** Disabled by default for reproducibility. Enable via CLI flags (`--allow-npm`, `--allow-github`), environment variables (`VAELHEARTH_ALLOW_NPM=1`, `VAELHEARTH_ALLOW_GITHUB=1`), project local config (`.vaelenv.local.toml` `[js]`), or global config (`vh config set --global js.allow_npm true` / `js.allow_github true`). `npm:` packages load pure ESM via content-verified CAS storage with zero `node_modules` and zero lifecycle scripts.
- **`node:*` decision:** Kept disabled by default to preserve `vaelhearth-policy` capability gates, isolated `TaskContext.env`, and secret redaction across Vaelhearth/VaelFlow hosts; scripts should use `vael:*` built-ins or pure-ESM packages.
