# `vael-mod-tasks`

Standalone, embedder-agnostic `vael:tasks` QuickJS host module and JS task/job definition parsers (`parse_task_object`, `parse_job_object`, `parse_js_schedule`), extracted for reuse across Vaelhearth, Vaelflow, and future VaelJS-backed tools.

## Responsibilities

- Exposes `vael:tasks` bindings: `task`, `job`, `getInput`, `setOutput`, `getOutput`, `exportEnv`, `addPath`, `addMask`, `state`.
- Defines `StateHostBridge` and builds `ctx.state` (`get`, `set`, `has`, `delete`, `all`, `save`, `merge`, `clear`, `scopes`, `forScope`) scoped to `workflow/task` or `workflow/job/task`.
- Builds the `TaskContext` (`ctx`) JS object passed to `run(ctx)` and lifecycle hooks (`if`, `force`, `timeout`) via `TaskContextMeta`, `TaskContextBindings`, and `build_task_context_object` (`outputs`, `env`, `state`, `cwd`, `projectRoot`, `inputs`, `matrix`, `outcomes`, `success`, `failure`, `exportEnv`, `addPath`, `addMask`, `args`, `meta`, etc.).
- Parses JavaScript task and job objects into `vaelhearth-core` IR (`TaskDefinition`, `JobDefinition`, `StepDefinition`, `StrategyConfig`, `ScheduleSpec`).
- Captures persistent QuickJS function handles for JS `run()` callbacks (keyed by task name or step ID `id`, falling back to `"{job_name}:step:{idx + 1}"`) and JS lifecycle hooks inside `hook_handlers` (`task:<name>:<hook>`, `job:<name>:<hook>`, `step:<id>:<hook>`).

## Important Lifetime Note

`TasksModuleContext` holds `Persistent<rquickjs::Function<'static>>` handles inside `task_handlers`, `step_handlers`, and `hook_handlers`. Embedders must clear all three handler maps before dropping `rquickjs::Context` / `rquickjs::Runtime`. See [JavaScript API docs](../../docs/js-api/vael-tasks.md).
