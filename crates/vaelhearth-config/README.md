# `vaelhearth-config`

Manifest discovery, multi-format parsing, local overlay merging, and export rendering for Vaelhearth projects.

## Supported Entry Points & Formats

- Discovers entry points in priority order (`vaelenv.ts`, `.vaelenv.ts`, `.vaelenv.yaml`/`yml`/`toml`/`json`/`jsonc`, `vaelenv.*`, `.vaelenv`), plus gitignored local private overlays (`.vaelenv.local.*`) with symlink-escape protection.
- Parses YAML, TOML, JSON/JSONC (comment stripping), and `.vaelenv` dotenv manifests into `vaelhearth_core::Project`.
- Exports resolved projects back to static YAML, TOML, JSON, or `.vaelenv` snapshots (`export` module).
