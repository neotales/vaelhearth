# `vaelhearth-tools`

Tool and runtime lifecycle manager, multi-provider installer (`github`, `aqua`, `archive`, `cargo`, `go`, `default`, OS PMs), 3-target (`project`, `user`, `host`) manager, multi-call shims, and OSPM package-manager registry built on [`submodules/rs-ospm`](../../submodules/rs-ospm/README.md).

## Modules & Responsibilities

- **`providers`:** Resolves provider shorthands (`github:owner/repo`, `aqua:owner/repo`, `cargo:...`, `go:...`), OS compatibility skips (`choco`/`winget`/`scoop` on Linux/macOS skipped cleanly), `default` OS PM auto-detection (`VAELHEARTH_DEFAULT_OSPM` override), and `ToolTarget` (`project` | `user` | `host`) validation (`VH345`).
- **`github`:** GitHub Release discovery (`neotales-ospm-github` + authenticated/loopback HTTPS support), mise-style asset matching (`assetPattern`, `targetTemplates`, `osMapping`, `archMapping`, `include`/`exclude`, `libc`), `format: "raw"` single-file installs, `"src:dest"` archive member renaming, and TOFU + checksum-asset SHA-256 verification.
- **`aqua`:** Parses Aqua YAML recipes from local `registryPath` or cached `aquaproj/aqua-registry`, applying `overrides`, `format_overrides`, `version_overrides`, `replacements`, Go templates, and `files`.
- **`shims`:** Manages `$VAELHEARTH_DATA_HOME/shims` multi-call `vh` symlinks / Windows `.cmd` wrappers and cwd-aware binary resolution (`project` -> `user` -> host `PATH`).
- **`ospm_registry`:** Implements `vael_mod_ospm::OspmHostBridge` for `vael:ospm` / `vael:tools.ospm` across 18 OS and language package managers.
- **`ToolManager` / `RuntimeManager`:** Immutable installs under `$VAELHEARTH_DATA_HOME/installs/<provider>/<id>/<version>/bin` (plus legacy `tools/` compat), `vaelenv.lock` TOFU/locked verification, `user` (`~/.local/bin`) / `host` (`/usr/local/bin`) placement, and `vael:tools` `ToolBridgeImpl`.

See [`docs/tools.md`](../../docs/tools.md), [`docs/js-api/vael-tools.md`](../../docs/js-api/vael-tools.md), and [`docs/js-api/vael-ospm.md`](../../docs/js-api/vael-ospm.md).
