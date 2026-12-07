# `vael:tasks`

Provided by the reusable [`vael-mod-tasks`](../../crates/vael-mod-tasks/README.md) crate. Registers tasks and jobs programmatically and exchanges inputs/outputs between DAG nodes and job steps.

```ts
import {
  task,
  job,
  getInput,
  setOutput,
  getOutput,
  exportEnv,
  addPath,
  addMask,
} from "vael:tasks";
```

## Exports

### `task(name: string, def: TaskDefinition): void`

Registers a task in the evaluated project manifest.

**`TaskDefinition` fields:**
- `id?: string`, `name?: string`, `desc?: string` (alias `description`), `help?: string` (printed when running `vh <task> --help` / `vh <task> -h`, `vh run <task> --help` / `-h`, or `vh task help <task>`)
- `inputs?: Record<string, string | number | boolean | TaskInputSpec> | Array<TaskInputSpec & { name: string }>` (alias `parameters`): task-specific input declarations with defaults, `required`, `type` (`"string" | "bool" | "int"`), and `desc`/`description`. Task defaults merge with `-i/--input` CLI flags (`-i` wins) into `ctx.inputs` and `getInput()`.
- `with?: Record<string, string>`: static task input bindings.
- `use?: string` (alias `uses`): runner name. Defaults to `"exec"`, which executes portable `.vrun` scripts via `neotales-exec-script` (aliases: `"portable"`, `"shell"`, `"vrun"`, `"exec-script"` — no external `bash`/`pwsh`/`nu` required). Other supported values: `"raw"` / `"argv"` (direct `neotales-exec` single-command spawn), `"vaeljs"`, or any explicit `neotales-run-script` runtime (`"bash"`, `"pwsh"`, `"python"`, `"nu"`, `"go"`, etc.). Automatically set to `"vaeljs"` when `run` is a function.
- `run?: string | ((ctx?: TaskContext) => RunResult | Promise<RunResult>)`: command/script text or JS handler function (`vael:results` `ok()`/`fail()` returns are unwrapped natively). Taking no parameters (`run() {}`) or receiving `ctx` (`run(ctx) {}`) are both supported (see `TaskContext` below and the `run()` return contract in [README.md](README.md#task--step-run-return-contract)).
- `args?: string[]`
- `cwd?: string`
- `env?: Record<string, string>`
- `needs?: string[]`
- `before?: string[]`, `after?: string[]`
- `extends?: string`, `template?: boolean`
- `if?: string | boolean | ((ctx?: TaskContext) => boolean | Promise<boolean>)` — closed predicate string (`env.*`, `outputs.*.*`, `matrix.*`, `always`, `failure`, `success`, `os`), boolean literal, or JS predicate function receiving `TaskContext`. Non-function strings behave identically to YAML.
- `force?: string | boolean | ((ctx?: TaskContext) => boolean | Promise<boolean>)` — force condition string, boolean, or JS predicate function (`-F/--force` also forces execution).
- `timeout?: number | ((ctx?: TaskContext) => number | null | undefined | Promise<number | null | undefined>)` — execution timeout in seconds, or JS function computing it dynamically.
- `strategy?: { matrix?: Record<string, Array<string | number | boolean>>; failFast?: boolean; maxParallel?: number }` (plus shorthand `matrix?: ...`) — GitHub Actions-style matrix expansion & concurrency control (`failFast` defaults to `true`).
- `allowFailure?: boolean` (alias `allow_failure`)
- `schedule?: string | ScheduleSpec` (alias `cron`)
- `capabilities?: string[]`

### `job(name: string, def: JobDefinition): void`

Registers an ordered multi-step job pipeline.

**`JobDefinition` fields:**
- `id?: string`, `name?: string`, `desc?: string` (alias `description`), `help?: string` (printed when running `vh <task> --help` / `vh <task> -h`, `vh run <task> --help` / `-h`, or `vh task help <task>`)
- `inputs?: Record<string, string | number | boolean | TaskInputSpec> | Array<TaskInputSpec & { name: string }>` (alias `parameters`): task-specific input declarations with defaults, `required`, `type` (`"string" | "bool" | "int"`), and `desc`/`description`. Task defaults merge with `-i/--input` CLI flags (`-i` wins) into `ctx.inputs` and `getInput()`.
- `with?: Record<string, string>`: static task input bindings.
- `needs?: string[]`
- `strategy?: { matrix?: Record<string, Array<string | number | boolean>>; failFast?: boolean; maxParallel?: number }` (plus shorthand `matrix?: ...`) — expands matrix instances across independent waves up to `maxParallel` (or `-j`/`--jobs`).
- `steps?: Array<string | StepDefinition>` — each step may reference `task: string` or define an inline `run` string or JS `run()` callback (`id` on the step is used to key its registered JS handler), plus `name`, `use`/`uses`, `env`, `cwd`, `if` (string | bool | function), `force` (string | bool | function), `timeout` (number | function), and `allowFailure`/`allow_failure`.
- `env?: Record<string, string>`, `cwd?: string`, `if?: string | boolean | ((ctx?: TaskContext) => boolean | Promise<boolean>)`, `force?: ...`, `timeout?: ...`
- `schedule?: string | ScheduleSpec` (alias `cron`)

### `exportEnv(key: string, value: string): void`

Explicitly exports an environment variable to downstream steps/tasks in the current pipeline run (without mutating the host process or concurrent siblings).

### `addPath(dir: string): void`

Prepends a directory to `PATH` for downstream steps/tasks in the current pipeline run.

### `addMask(secret: string): void`

Registers a sensitive string so any matching occurrence printed by this or downstream steps is redacted as `[REDACTED]`.

### `getInput(name: string): string | undefined`

Reads a task/job CLI input parameter (`--input name=value`).

### `setOutput(name: string, value: string): void`

Sets an output key for the currently running task or step (can be combined with returning an outputs object from `run()`).

### `getOutput(taskName: string, key: string): string | undefined`

Reads a previously completed upstream task or step output within the same `vh run` or `vh job run` execution.

## `TaskContext` (`ctx`)

Every JS `run(ctx)` callback on a task or inline job step is invoked with a `TaskContext` object (handlers that omit the parameter `run() {}` continue to work identically):

```ts
interface TaskContext {
  // Identity & execution metadata (also grouped under `ctx.meta`)
  id: string;
  name: string;
  kind: "task" | "step";
  desc: string | null;
  description: string | null;
  help: string | null;
  needs: string[];
  uses: string;
  context: string;
  cwd: string;
  projectRoot: string;
  args: string[];
  force: boolean;
  timeout: number | null;
  allowFailure: boolean;
  meta: {
    id: string;
    name: string;
    kind: "task" | "step";
    desc: string | null;
    description: string | null;
    help: string | null;
    needs: string[];
    uses: string;
    context: string;
    cwd: string;
    projectRoot: string;
    force: boolean;
    timeout: number | null;
    allowFailure: boolean;
  };

  // Matrix cell & upstream execution status
  matrix: Record<string, string>;
  outcomes: Record<string, string>;
  success: boolean;
  failure: boolean;

  // Resolved environment (isolated per task/step; env.set is local-only)
  env: Record<string, string> & {
    get(key: string): string | undefined;
    set(key: string, value: string): void;
    has(key: string): boolean;
    all(): Record<string, string>;
  };

  // Explicit downstream propagation & secret masking
  exportEnv(key: string, value: string): void;
  addPath(dir: string): void;
  addMask(secret: string): void;

  // Inputs & upstream task/step outputs
  inputs: Record<string, string>;
  outputs: Record<string, Record<string, string>>;
  getInput(name: string): string | undefined;
  setOutput(name: string, value: string): void;
  getOutput(taskName: string, key: string): string | undefined;

  // Subprocess execution (inherits `ctx.cwd` and live `ctx.env`)
  cmd(programOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): TaskCommand;
  run(cmdOrProgramOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): Promise<TaskCommandStatus>;
  runSync(cmdOrProgramOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): TaskCommandStatus;
  output(cmdOrProgramOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): Promise<TaskCommandOutput>;
  outputSync(cmdOrProgramOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): TaskCommandOutput;
  spawn(cmdOrProgramOrArgv: string | string[] | TaskCommand, argsOrOpts?: string[] | TaskCommandOptions, opts?: TaskCommandOptions): TaskChildProcess;
}
```

### Subprocess Helpers on `ctx` (`cmd`, `run`, `runSync`, `output`, `outputSync`, `spawn`)

Every command launched through `ctx` automatically inherits:
- **`ctx.cwd`** as its default working directory (relative `.cwd("sub")` or `{ cwd: "sub" }` overrides resolve against `ctx.cwd`), and
- **live `ctx.env`** (the task's resolved environment snapshot, including `.vaelenv`, `env:`, `dotenv:`, CLI `-e`, upstream `exportEnv`, and prior `ctx.env.set(k, v)` calls), overlaid by explicit `.env()`/`.envs()`/`opts.env` and respecting `.envRemove()` / `.envClear()`.

```ts
task("build", {
  cwd: "services/api",
  env: { RUST_LOG: "info" },
  async run(ctx) {
    // Inherits ctx.cwd ("services/api") and ctx.env.RUST_LOG
    ctx.env.set("BUILD_TAG", "local");

    // 1. Capture stdout/stderr asynchronously (or use ctx.outputSync synchronously)
    const ver = (await ctx.output("rustc", ["--version"])).validate().text().trim();

    // 2. Fluent builder with relative cwd resolution and env overrides
    const res = ctx
      .cmd("cargo", ["test"])
      .cwd("crates/core")
      .env("EXTRA", "1")
      .outputSync()
      .validate();

    // 3. Inherited-stdio status check (`run` / `runSync`)
    const status = await ctx.run(["git", "status", "--short"]);

    // 4. Streaming child handle (`spawn`) with `using` disposal support
    const child = ctx.spawn("cat", { stdin: "piped", stdout: "piped" });
    await child.writeStdin(`built ${ver}\n`);
    child.closeStdin();
    const echoed = (await child.waitWithOutput()).text();

    return { ver, ok: String(res.success && status.success), echoed };
  },
});
```

- **`TaskCommand` builder methods:** `.arg(v)`, `.args(vs)`, `.cwd(dir)`, `.env(k, v)`, `.envs(obj)`, `.envRemove(k)`, `.envClear()`, `.stdin(modeOrData)`, `.stdout(mode)`, `.stderr(mode)`, `.timeout(ms)`, `.killSignal(sig)`, `.killGrace(ms)`, `.maxOutputBytes(bytes)`, `.toArgs()`, plus terminal `.run()`, `.runSync()`, `.output()`, `.outputSync()`, `.exec()`, `.execSync()`, `.spawn()`.
- **`TaskCommandOutput`:** `code`, `signal`, `success`, `timedOut`, `truncated`, `stdout` (`Uint8Array`), `stderr` (`Uint8Array`), `.text()`, `.lines()`, `.json()`, `.errorText()`, `.stderrText()`, `.errorLines()`, `.errorJson()`, and `.validate(predicate?, failOnStderr?)`.
- **`TaskChildProcess`:** `pid`, `writeStdin`/`writeStdinSync`, `closeStdin`, `readStdout`/`readStdoutSync`, `readStderr`/`readStderrSync`, `kill(sig?)`, `tryWait()`, `wait`/`waitSync`, `waitWithOutput`/`waitWithOutputSync` (alias `output()`), and `[Symbol.dispose]` / `[Symbol.asyncDispose]`.

## Subprocess Isolation, Command Files & Workflow Commands

Every task and job step runs in an **isolated** copy of the resolved environment: mutating an env variable locally (`export FOO=bar`, `ctx.env.set("FOO", "bar")`) never leaks into host global state, sibling parallel matrix jobs, or unrelated downstream steps.

To pass values downstream across steps or dependent jobs/tasks, use one of three explicit mechanisms (supported across **all** runners — `exec`, `bash`, `pwsh`, `python`, `vaeljs`, etc.):

1. **`TaskContext` / `vael:tasks` helpers (JS):** `ctx.exportEnv(k, v)`, `ctx.addPath(dir)`, `ctx.addMask(secret)`, `ctx.setOutput(k, v)` (or returning an outputs object from `run()`).
2. **Command log lines on stdout (`::command::`):**
   - `::set-output name=<key>::<value>`
   - `::set-env name=<key>::<value>` (alias `::export-env`)
   - `::add-path::<dir>`
   - `::add-mask::<secret>` (scrubs the value from all subsequent logs as `[REDACTED]`)
   - GitHub Actions percent-escaping (`%25`, `%0D`, `%0A`, `%3A`, `%2C`) is automatically unescaped.
3. **Ephemeral per-action command files (injected into env):**
   - `VH_ENV` (alias `VAELHEARTH_ENV`): append `KEY=VALUE` or heredoc `KEY<<EOF\n...\nEOF`
   - `VH_OUTPUT` (alias `VAELHEARTH_OUTPUT`): append `key=value` or heredoc `key<<EOF\n...\nEOF`
   - `VH_PATH` (alias `VAELHEARTH_PATH`): append one directory path per line

