# `vhearth` (`vh`)

Binary and library crate for the **Vaelhearth** CLI (`vhearth` canonical binary and `vh` short alias).

## Commands & Responsibilities

- **Project & Environment:** `init`, `validate`, `inspect`, `export`, `cache clear|status`, `config get|set|unset|list`, `workspace list`, `shell activate|deactivate`.
- **Execution:** `exec` (`x`), `run` (`r`) for DAG tasks, `job run|list` for ordered pipelines, and shorthand direct `<task>` dispatch. Supports `--strict-trust`, `-F/--force`, `--cwd`, `-c/--context`, `-e/--env`, `-E/--dotenv`.
- **Tools, Vaults, State & Trust:** `tool`, `runtime`, `vault`, `state` (`list`, `get`, `set`, `clear`, `apply`), `trust`, `inventory`, `remote`.
- **Scheduling:** `schedule list|validate|next|export` (`systemd`, `cron`, `launchd`, Windows Task Scheduler XML).

## Documentation

- Architecture & roadmap: [`docs/PLAN.md`](../../docs/PLAN.md)
- Tools & Package Managers guide: [`docs/tools.md`](../../docs/tools.md)
- Secret Vaults guide: [`docs/vaults.md`](../../docs/vaults.md)
- Repo-authored JS APIs (`vael:hearth`, `vael:tasks`, `vael:tools`, `vael:ospm`, `vael:vaults`, `vael:inventory`, `vael:cron`, `vael:exec.shellSync`): [`docs/js-api/README.md`](../../docs/js-api/README.md)
