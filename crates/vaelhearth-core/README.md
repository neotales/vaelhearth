# `vaelhearth-core`

Foundational domain model, diagnostics, DAG/job planner, predicate evaluator, and 5-field UTC cron scheduler for Vaelhearth (and shared with `vael-mod-*` crates).

## Modules

- **`model`:** Core IR (`Project`, `EnvironmentEntry`, `DotenvImport`, `PathOperation`, `ToolDeclaration`, `VaultDeclaration`, `TaskDefinition` including `stateful` / `state`, `JobDefinition`, `InventoryConfig`, `RemoteModuleSpec`, `ScheduleSpec`).
- **`diagnostics`:** Structured `Diagnostic`, `DiagnosticCategory`, `DiagnosticSeverity`, and `SourceSpan`.
- **`planner`:** Task DAG resolution (`needs`, `before`/`after` hooks, template `extends` inheritance, cycle detection, `plan_stateful_tasks` for `state: true` DSC targets) and job step planning (`StepDefinition` with `id` / `"{job}:step:{idx}"` step IDs).
- **`predicate`:** Expression evaluator for `if:` and `force:` clauses (`env.*`, `outputs.*.*`, `inputs.*`, `state.*`, `context`, `os`, `always`, `failure`, `success`).
- **`commands`:** CI/CD stdout/file command parsing (`::add-mask::`, `::set-output`, `::set-env`/`::export-env`, `::add-path::`, `::set-state`).
- **`schedule`:** 5-field POSIX cron + `@macros`, UTC next-run calculation, and exporters for `systemd`, `cron`, `launchd`, and Windows Task Scheduler.
