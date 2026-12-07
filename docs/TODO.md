# Vaelhearth Roadmap & TODOs

## 1. Official VS Code & OpenVSX Extension (`vaelhearth-vscode`)

While **zero-extension** TypeScript IntelliSense (`vh init --kind ts`, `vh types init`, `tsconfig.json`) and built-in `.vscode/tasks.json` already work across VS Code and forks today, an official extension published to **Visual Studio Marketplace** and **OpenVSX** (supporting **VS Code, Cursor, Windsurf, VSCodium, Trae, Positron**, etc.) is planned to deliver deep workflow integration:

- **Native Task Runner (`vscode.TaskProvider`):**
  - Auto-discover tasks and jobs via `vh task list --format json` and `vh job list --format json` (and workspace members via `vh workspace list --format json`).
  - Surface every Vaelhearth task/job under **Terminal -> Run Task...** with problem matchers, `-c/--context` selection, `-i/--input` prompts, `--dry-run`, and `--allow-npm`/`--allow-github` toggles.
- **Vaelhearth Explorer Sidebar (TreeView):**
  - Unified tree view for **Tasks**, **Jobs**, **State (`state: true` DSC status)**, **Tools & Locks (`vaelenv.lock`)**, **Contexts**, **Schedules**, and **Vault keys** (masked by default).
- **Editor Authoring & CodeLens:**
  - Inline **Run | Dry Run | Plan** CodeLens actions directly above `task("...", ...)` and `job("...", ...)` calls in `.vaelenv.ts` / `vaelenv.ts`, and YAML/TOML task keys.
  - Automatic `.vaelhearth/types/` provisioning on workspace open when `.vaelenv.ts` or `vaelenv.ts` is detected.
  - Auto-associate [`docs/schemas/`](schemas/) JSON Schemas for `vaelenv.yaml`, `vaelenv.json`, `vaelenv.toml`, and `vaelenv.lock`.
- **Optional Language Server Integration (`vaeljs-lsp`):**
  - Integrate upstream `vaeljs-lsp` for live module diagnostics, hover/go-to-definition across `gh:` and `npm:` virtual URLs, and redaction-aware log formatting.

## 2. Additional Vault & OSPM Drivers

- Wire remaining `submodules/rs-vaults` drivers (`aws`, `azure`, `gcp`, `hashicorp/openbao`, `infisical`, `keepass`, `vaultwarden`, `os` keyring, `local-json`) — see [`docs/vaults.md`](vaults.md).
- Wire `gitlab` provider and native `submodules/rs-ospm` `aqua`/`github` crates once offline dependencies are aligned — see [`docs/tools.md`](tools.md).
