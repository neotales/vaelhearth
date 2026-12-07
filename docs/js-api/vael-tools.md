# `vael:tools`

Provided by the reusable [`vael-mod-ospm`](../../crates/vael-mod-ospm/README.md) crate backed by [`vaelhearth-tools`](../../crates/vaelhearth-tools/README.md) and `submodules/rs-ospm`. See [`docs/tools.md`](../tools.md) for the full architecture, source/archive verification rules, lockfile lifecycle, and CLI reference.

```ts
import {
  ospm,
  requireTool,
  listTools,
  whichTool,
  toolPath,
  installTool,
  ensureTool,
} from "vael:tools";
```

## Supported Providers, 3 Targets & Sources

- **3 install targets (`target`):** `"project"` (isolated versioned directory `$VAELHEARTH_DATA_HOME/installs/...` or `tools/...`), `"user"` (`~/.local/bin` or `VAELHEARTH_USER_BIN`), `"host"` (machine/system package manager or `/usr/local/bin` / `VAELHEARTH_HOST_BIN`). Omitting `target` chooses each provider's natural default (`project` for `aqua`/`github`/`cargo`/`go`/`archive`, `user` for `winget`/`scoop`/`brew`, `host` for `choco`/`apt`/`pacman`/`dnf`/`yum`/`apk`/`zypper`). Explicitly requesting an unsupported target for a provider fails with **`VH345`**.
- **OS mismatch skipping:** OS-bound providers (e.g. `choco`/`winget`/`scoop` on Linux/macOS, `apt`/`dnf` on macOS/Windows) or declarations excluded by `os:` are cleanly skipped (`status: "skipped"`).
- **`default` provider:** Resolves dynamically to the host's native package manager (`winget`/`choco`/`scoop` on Windows, `brew` on macOS, `apt`/`dnf`/`pacman`/`apk`/`zypper`/`yum` on Linux, overridable via `VAELHEARTH_DEFAULT_OSPM`).
- **GitHub & Aqua providers:** Supports `github:owner/repo` and `aqua:owner/repo` shorthand IDs, mise-style `assetPattern` / `targetTemplates` / `include` / `exclude` / `libc` / `format: "raw"`, Aqua `registryPath` + cached `aquaproj/aqua-registry`, and TOFU + `vaelenv.lock` SHA-256 pinning.
- **Imperative package managers (`cargo`, `go`, `apt`, `brew`, `choco`, etc.):** Also available imperatively on [`ospm`](vael-ospm.md) (`ospm.find(...)`).

## Types

```ts
type ToolProvider =
  | "default"
  | "aqua"
  | "github"
  | "gitlab"
  | "archive"
  | "cargo"
  | "go"
  | "npm"
  | "pnpm"
  | "bun"
  | "deno"
  | "uv"
  | "pipx"
  | "apt"
  | "pacman"
  | "brew"
  | "choco"
  | "winget"
  | "scoop"
  | "dnf"
  | "yum"
  | "apk"
  | "zypper";

type ToolTarget = "project" | "user" | "host";

type ToolSpec =
  | string // e.g. "ripgrep" or "github:BurntSushi/ripgrep" or "aqua:cli/cli"
  | {
      id: string;
      version?: string;
      provider?: ToolProvider;
      target?: ToolTarget;
      scope?: "project" | "global"; // deprecated alias for target
      os?: string | string[];
      repo?: string; // "owner/repo" override for github/aqua
      apiBase?: string;
      assetPattern?: string; // supports {os}, {arch}, {version}, {tag}, {ext}
      targetTemplates?: Record<string, string>; // keyed by e.g. "linux/x86_64"
      osMapping?: Record<string, string>;
      archMapping?: Record<string, string>;
      include?: string[];
      exclude?: string[];
      libc?: "gnu" | "musl" | "auto";
      versionPrefix?: string;
      prerelease?: boolean;
      format?: "tar.gz" | "tar.xz" | "tar.bz2" | "tar" | "zip" | "raw";
      stripComponents?: number;
      binPath?: string;
      registryPath?: string; // local Aqua registry file or dir override
      registryRef?: string;  // Aqua registry ref (default "main")
      url?: string;
      sha256?: string;
      checksumAsset?: string;
      binaries?: string[];   // supports "src:dest" renames
      locked?: boolean;
    };

interface ToolStatusInfo {
  id: string;
  version: string | null;
  installed: boolean;
  skipped: boolean;
  reason?: string | null;
  provider?: string | null;
  target?: ToolTarget | null;
  binDir: string | null;
  binaries: string[];
}
```

## Exports

### `requireTool(spec: ToolSpec): void`

Declaratively adds a project-scoped tool requirement during configuration evaluation (equivalent to adding an entry to `tools:` in `vaelenv.yaml`).

### `listTools(): ToolStatusInfo[]`

Lists declared and installed tools visible to the current project.

### `whichTool(binary: string): string | undefined`

Resolves an executable binary name from installed managed tools or active `PATH`.

### `toolPath(id: string): string | undefined`

Returns the installation root directory for tool `id` if installed with a valid receipt.

### `installTool(spec: ToolSpec, opts?: object): ToolStatusInfo`

Capability-gated (`Capability::ToolInstall`; fails with `VH501` in restricted mode without grant). Installs the specified tool via the host bridge and returns its `ToolStatusInfo`.

### `ensureTool(spec: ToolSpec): ToolStatusInfo`

Capability-gated (`Capability::ToolInstall`). Installs the tool if missing or verifies existing receipted installation and returns `ToolStatusInfo`.

### `ospm`

Re-exported [`vael:ospm`](vael-ospm.md) registry object (`find`, `get`, `list`, `available`, `has`) for system and ecosystem package managers (`choco`, `brew`, `apt`, `pacman`, `winget`, `scoop`, `dnf`, `cargo`, `go`, `npm`, `pnpm`, `bun`, `deno`, `uv`, `pipx`). See [`vael:ospm`](vael-ospm.md) for full handle methods and async examples.
