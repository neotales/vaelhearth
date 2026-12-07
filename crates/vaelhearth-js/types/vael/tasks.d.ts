/**
 * Vaelhearth tasks, ordered jobs, TaskContext, and desired-state store.
 */
declare module "vael:tasks" {
  import type { Result } from "vael:results";

  export interface TaskInputSpec {
    type?: "string" | "bool" | "boolean" | "int" | "integer";
    required?: boolean;
    default?: string | number | boolean;
    desc?: string;
    description?: string;
    long?: string;
    short?: string;
    position?: number;
    repeatable?: boolean;
    selection?: Array<string | number | boolean>;
    choices?: Array<string | number | boolean>;
  }

  export interface StrategyConfig {
    matrix?: Record<string, Array<string | number | boolean>>;
    failFast?: boolean;
    fail_fast?: boolean;
    maxParallel?: number;
    max_parallel?: number;
  }

  export interface TaskScheduleConfig {
    cron: string;
    timezone?: string;
    enabled?: boolean;
  }

  export interface TaskState {
    readonly scope: string;
    get<T = unknown>(key: string): T | undefined;
    set(key: string, value: unknown): void;
    has(key: string): boolean;
    delete(key: string): boolean;
    all(): Record<string, unknown>;
    save(entries: Record<string, unknown>): void;
    merge(entries: Record<string, unknown>): void;
    clear(): void;
    scopes(): string[];
    forScope(customScope: string): TaskState;
  }

  export interface TaskContextEnv extends Record<string, string> {
    get(key: string): string | undefined;
    set(key: string, value: string): void;
    has(key: string): boolean;
    all(): Record<string, string>;
  }

  export interface TaskContextMeta {
    readonly id: string;
    readonly name: string;
    readonly kind: "task" | "step";
    readonly desc: string | null;
    readonly description: string | null;
    readonly help: string | null;
    readonly needs: string[];
    readonly uses: string;
    readonly context: string;
    readonly cwd: string;
    readonly projectRoot: string;
    readonly force: boolean;
    readonly timeout: number | null;
    readonly allowFailure: boolean;
    readonly stateful: boolean;
    readonly stateScope: string;
  }

  export type TaskSignalName =
    | "SIGINT"
    | "SIGTERM"
    | "SIGKILL"
    | "SIGHUP"
    | "SIGQUIT"
    | "SIGUSR1"
    | "SIGUSR2";

  export type TaskStdioMode = "inherit" | "piped" | "null";

  export interface TaskCommandOptions {
    cwd?: string;
    env?: Record<string, string>;
    envRemove?: string[];
    clearEnv?: boolean;
    stdin?: TaskStdioMode | string | Uint8Array;
    stdout?: TaskStdioMode;
    stderr?: TaskStdioMode;
    timeoutMs?: number;
    killSignal?: TaskSignalName | string;
    killGraceMs?: number;
    maxOutputBytes?: number;
  }

  export interface TaskCommandStatus {
    readonly code: number;
    readonly signal: string | null;
    readonly success: boolean;
    readonly timedOut: boolean;
  }

  export interface TaskCommandOutput extends TaskCommandStatus {
    readonly truncated: boolean;
    readonly stdout: Uint8Array;
    readonly stderr: Uint8Array;
    text(): string;
    lines(): string[];
    json<T = unknown>(): T;
    errorText(): string;
    stderrText(): string;
    errorLines(): string[];
    errorJson<T = unknown>(): T;
    validate(predicate?: (code: number) => boolean, failOnStderr?: boolean): this;
  }

  export interface TaskWaitOutputOptions {
    maxOutputBytes?: number;
    timeoutMs?: number;
  }

  export interface TaskChildProcess {
    readonly pid: number;
    writeStdin(data: string | Uint8Array): Promise<void>;
    writeStdinSync(data: string | Uint8Array): void;
    closeStdin(): void;
    readStdout(maxBytes?: number): Promise<Uint8Array | null>;
    readStdoutSync(maxBytes?: number): Uint8Array | null;
    readStderr(maxBytes?: number): Promise<Uint8Array | null>;
    readStderrSync(maxBytes?: number): Uint8Array | null;
    kill(signal?: TaskSignalName | string): void;
    tryWait(): TaskCommandStatus | null;
    wait(): Promise<TaskCommandStatus>;
    waitSync(): TaskCommandStatus;
    waitWithOutput(opts?: TaskWaitOutputOptions): Promise<TaskCommandOutput>;
    waitWithOutputSync(opts?: TaskWaitOutputOptions): TaskCommandOutput;
    output(opts?: TaskWaitOutputOptions): Promise<TaskCommandOutput>;
    [Symbol.dispose](): void;
    [Symbol.asyncDispose](): Promise<void>;
  }

  export interface TaskCommand {
    arg(value: string): this;
    args(values: string[]): this;
    cwd(path: string): this;
    env(key: string, value: string): this;
    envs(entries: Record<string, string>): this;
    envRemove(key: string): this;
    envClear(): this;
    stdin(modeOrData: TaskStdioMode | string | Uint8Array): this;
    stdout(mode: TaskStdioMode): this;
    stderr(mode: TaskStdioMode): this;
    timeout(ms: number): this;
    killSignal(signal: TaskSignalName | string): this;
    killGrace(ms: number): this;
    maxOutputBytes(bytes: number): this;
    toArgs(): string[];
    run(): Promise<TaskCommandStatus>;
    runSync(): TaskCommandStatus;
    output(): Promise<TaskCommandOutput>;
    outputSync(): TaskCommandOutput;
    exec(): Promise<TaskCommandOutput>;
    execSync(): TaskCommandOutput;
    spawn(): TaskChildProcess;
  }

  export interface TaskContext extends TaskContextMeta {
    readonly args: string[];
    readonly meta: TaskContextMeta;
    readonly matrix: Record<string, string>;
    readonly outcomes: Record<string, string>;
    readonly success: boolean;
    readonly failure: boolean;
    readonly env: TaskContextEnv;
    readonly state: TaskState;
    readonly inputs: Record<string, string>;
    readonly outputs: Record<string, Record<string, string>>;
    exportEnv(key: string, value: string): void;
    addPath(dir: string): void;
    addMask(secret: string): void;
    getInput(name: string): string | undefined;
    setOutput(name: string, value: string): void;
    getOutput(taskName: string, key: string): string | undefined;
    cmd(program: string, args: string[], opts?: TaskCommandOptions): TaskCommand;
    cmd(program: string, opts?: TaskCommandOptions): TaskCommand;
    cmd(argv: string[], opts?: TaskCommandOptions): TaskCommand;
    cmd(command: TaskCommand, opts?: TaskCommandOptions): TaskCommand;
    run(program: string, args: string[], opts?: TaskCommandOptions): Promise<TaskCommandStatus>;
    run(program: string, opts?: TaskCommandOptions): Promise<TaskCommandStatus>;
    run(argv: string[], opts?: TaskCommandOptions): Promise<TaskCommandStatus>;
    run(command: TaskCommand, opts?: TaskCommandOptions): Promise<TaskCommandStatus>;
    runSync(program: string, args: string[], opts?: TaskCommandOptions): TaskCommandStatus;
    runSync(program: string, opts?: TaskCommandOptions): TaskCommandStatus;
    runSync(argv: string[], opts?: TaskCommandOptions): TaskCommandStatus;
    runSync(command: TaskCommand, opts?: TaskCommandOptions): TaskCommandStatus;
    output(program: string, args: string[], opts?: TaskCommandOptions): Promise<TaskCommandOutput>;
    output(program: string, opts?: TaskCommandOptions): Promise<TaskCommandOutput>;
    output(argv: string[], opts?: TaskCommandOptions): Promise<TaskCommandOutput>;
    output(command: TaskCommand, opts?: TaskCommandOptions): Promise<TaskCommandOutput>;
    outputSync(program: string, args: string[], opts?: TaskCommandOptions): TaskCommandOutput;
    outputSync(program: string, opts?: TaskCommandOptions): TaskCommandOutput;
    outputSync(argv: string[], opts?: TaskCommandOptions): TaskCommandOutput;
    outputSync(command: TaskCommand, opts?: TaskCommandOptions): TaskCommandOutput;
    spawn(program: string, args: string[], opts?: TaskCommandOptions): TaskChildProcess;
    spawn(program: string, opts?: TaskCommandOptions): TaskChildProcess;
    spawn(argv: string[], opts?: TaskCommandOptions): TaskChildProcess;
    spawn(command: TaskCommand, opts?: TaskCommandOptions): TaskChildProcess;
  }

  export type TaskRunReturn =
    | void
    | null
    | Error
    | Record<string, unknown>
    | Result<void | null | Record<string, unknown>, unknown>;

  export type TaskCondition =
    | string
    | boolean
    | ((ctx: TaskContext) => boolean | Promise<boolean>);

  export type TaskTimeout =
    | number
    | ((ctx: TaskContext) => number | null | undefined | Promise<number | null | undefined>);

  export interface TaskDefinition {
    id?: string;
    name?: string;
    desc?: string;
    description?: string;
    help?: string;
    inputs?:
      | Record<string, string | number | boolean | TaskInputSpec>
      | Array<TaskInputSpec & { name: string }>;
    parameters?:
      | Record<string, string | number | boolean | TaskInputSpec>
      | Array<TaskInputSpec & { name: string }>;
    with?: Record<string, string>;
    use?: string;
    uses?: string;
    run?: string | ((ctx: TaskContext) => TaskRunReturn | Promise<TaskRunReturn>);
    args?: string[];
    cwd?: string;
    env?: Record<string, string>;
    needs?: string[];
    before?: string[];
    after?: string[];
    extends?: string;
    template?: boolean;
    if?: TaskCondition;
    force?: TaskCondition;
    timeout?: TaskTimeout;
    strategy?: StrategyConfig;
    matrix?: Record<string, Array<string | number | boolean>>;
    allowFailure?: boolean;
    allow_failure?: boolean;
    state?: boolean;
    stateful?: boolean;
    schedule?: string | TaskScheduleConfig;
    cron?: string | TaskScheduleConfig;
    capabilities?: string[];
  }

  export interface StepDefinition {
    id?: string;
    name?: string;
    task?: string;
    desc?: string;
    description?: string;
    use?: string;
    uses?: string;
    run?: string | ((ctx: TaskContext) => TaskRunReturn | Promise<TaskRunReturn>);
    args?: string[];
    cwd?: string;
    env?: Record<string, string>;
    with?: Record<string, string>;
    if?: TaskCondition;
    force?: TaskCondition;
    timeout?: TaskTimeout;
    allowFailure?: boolean;
    allow_failure?: boolean;
    state?: boolean;
    stateful?: boolean;
  }

  export interface JobDefinition {
    id?: string;
    name?: string;
    desc?: string;
    description?: string;
    help?: string;
    inputs?:
      | Record<string, string | number | boolean | TaskInputSpec>
      | Array<TaskInputSpec & { name: string }>;
    parameters?:
      | Record<string, string | number | boolean | TaskInputSpec>
      | Array<TaskInputSpec & { name: string }>;
    with?: Record<string, string>;
    needs?: string[];
    steps?: Array<string | StepDefinition>;
    cwd?: string;
    env?: Record<string, string>;
    if?: TaskCondition;
    force?: TaskCondition;
    timeout?: TaskTimeout;
    strategy?: StrategyConfig;
    matrix?: Record<string, Array<string | number | boolean>>;
    allowFailure?: boolean;
    allow_failure?: boolean;
    state?: boolean;
    stateful?: boolean;
    schedule?: string | TaskScheduleConfig;
    cron?: string | TaskScheduleConfig;
  }

  export function task(name: string, def: TaskDefinition): void;
  export function job(name: string, def: JobDefinition): void;
  export function getInput(name: string): string | undefined;
  export function setOutput(name: string, value: string): void;
  export function getOutput(taskName: string, key: string): string | undefined;
  export function exportEnv(key: string, value: string): void;
  export function addPath(dir: string): void;
  export function addMask(secret: string): void;
  export const state: TaskState;
}
