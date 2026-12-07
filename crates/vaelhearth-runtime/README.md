# `vaelhearth-runtime`

Project loader, environment/dotenv composer, process/script executor, DAG task/job runner, eval cache, and commit-pinned remote module manager.

## Key Modules

- **`project_loader`:** Loads declarative manifests or evaluates `vaelenv.ts` / `.vaelenv.ts`, writing SHA-256-keyed static cache entries to `$VAELHEARTH_CACHE_HOME/eval/`.
- **`env_resolver`:** Layered environment composition via `neotales-env` and `neotales-dotenv`, lazy `nv://` secret expansion, `PATH` composition, and CLI overrides.
- **`executor`:** Executes DAG task plans and ordered jobs across `"exec"` (the default when `use`/`uses` is omitted, backed by `neotales-exec-script` along with aliases `"portable"`, `"shell"`, `"vrun"`, `"exec-script"`), `"raw"` / `"argv"` (direct `neotales-exec` argv spawn), `vaeljs` (`vaelhearth-js`), and all explicit `neotales-run-script` runtimes (`bash`, `sh`, `pwsh`, `python`, `nu`, `go`, etc.), with `force`, `cwd`, `timeout`, `allow_failure`, post-failure `if: always` / `failure` recovery, `::set-state` command persistence, and `ospm_bridge` / `state_bridge` wiring.
- **`state`:** Thread-safe persistent JSON state store (`ProjectStateStore` at `.vaelhearth/state.json`) implementing `vael_mod_tasks::StateHostBridge` scoped by `workflow/task` or `workflow/job/task`.
- **`remote`:** Manages commit-pinned git remote modules cached under `$VAELHEARTH_CACHE_HOME/remote/`.
- **`inspect`:** Structured project inspection and workspace member enumeration.
