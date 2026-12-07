# `vael-mod-ospm`

Standalone, embedder-agnostic `vael:tools` and `vael:ospm` QuickJS host modules plus `ToolHostBridge` and `OspmHostBridge` traits wrapping OSPM tool and system package manager operations for Vaelhearth, Vaelflow, and future VaelJS-backed tools.

## Responsibilities

- Defines `ToolHostBridge`, `ToolInstallRequest`, and `ToolStatusInfo` (`vael:tools`).
- Defines `OspmHostBridge`, `OspmManagerInfo`, `OspmPackageInfo`, `OspmOpOptions`, and `OspmOpResult` (`vael:ospm`).
- Builds the frozen `vael:tools` JS object (including `.ospm`) via `build_tools_object` and the frozen `vael:ospm` registry JS object via `build_ospm_object` (`find`, `get`, `list`, `available`, `has` with async `PackageManagerHandle` methods).
- Supports declarative `requireTool(spec)` registration, capability-gated (`Capability::ToolInstall`) imperative `installTool()`, `ensureTool()`, `whichTool()`, `toolPath()`, `listTools()`, and async `ospm.find(...)` / `ospm.get(...)` operations.

## Usage

Implement `ToolHostBridge` and `OspmHostBridge` (e.g. via `vaelhearth-tools::ToolManager` and `vaelhearth-tools::OspmRegistry`) and wire `build_tools_object` / `build_ospm_object` into your QuickJS host registry. See [vael:tools docs](../../docs/js-api/vael-tools.md) and [vael:ospm docs](../../docs/js-api/vael-ospm.md).
