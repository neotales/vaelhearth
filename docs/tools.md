# Tools, Runtimes & Package Managers

Vaelhearth separates tooling into **two complementary layers** backed by [`crates/vaelhearth-tools`](../crates/vaelhearth-tools/README.md) and [`submodules/rs-ospm`](../submodules/rs-ospm/README.md):

1. **Declarative, target-aware project/user/host tools (`tools:` / `vh tool` / `vael:tools`)** — supports `aqua`, `github`, `gitlab`, `archive`, `cargo`, `go`, `default` OS package managers, and OS/language PMs across three explicit install targets (`project`, `user`, `host`), TOFU + `vaelenv.lock` SHA-256 pinning, zero-PATH-pollution `vh shell hook`, and multi-call `vh` shims (`vh tool reshim`).
2. **Imperative OS & language package managers (`ospm` via `vael:ospm` / `vael:tools.ospm`)** — direct JS handles to 31 system and language package managers for machine provisioning and `state: true` DSC tasks.

---

## 1. Three Install Targets & Provider Support

Every declared tool resolves a concrete **`provider`** (`default`, `aqua`, `github`, `gitlab`, `archive`, `cargo`, `go`, `winget`, `choco`, `scoop`, `win-installer`, `brew`, `macports`, `freebsd-ports`, `apt`, `pacman`, `dnf`, `yum`, `apk`, `zypper`, `flatpak`, `aur`, `npm`, `pnpm`, `bun`, `deno`, `uv`, `pipx`, `dotnet`, `gem`, `composer`, `cabal`, `jbang`, `luarocks`, `mint`, `mix`, `rv`) and validates its **`target`**: `"project" | "user" | "host"` (retaining `scope: "global"` as a backwards-compatible alias for `"user"`).

| Provider(s) | Natural Default Target | Supported Targets | OS Constraint / Skipping Behavior | Install & Placement Strategy |
| --- | --- | --- | --- | --- |
| `aqua`, `github`, `archive`, `gitlab` | `project` | `project`, `user`, `host` | Cross-platform (filterable with `os:`) | Extracted into immutable `$VAELHEARTH_DATA_HOME/installs/<provider>/<id>/<version>/bin` (legacy `tools/` also read); `user` links/copies to `~/.local/bin` (`VAELHEARTH_USER_BIN`); `host` links/copies to `/usr/local/bin` (`VAELHEARTH_HOST_BIN`) |
| `cargo`, `go` | `project` | `project`, `user`, `host` | Cross-platform | `cargo install --root <ver_dir>` / `GOBIN=<ver_dir>/bin go install <pkg>@<ver>`, linked to `user` / `host` bin when requested |
| `winget` | `user` | `user`, `host` | Windows only (**skipped** on Linux/macOS/FreeBSD) | Passes `--scope user` or `--scope machine` via `neotales-ospm-windows` |
| `scoop` | `user` | `user` | Windows only (**skipped** on Linux/macOS/FreeBSD) | User-scoped Scoop install via `neotales-ospm-windows` |
| `choco` | `host` | `host` | Windows only (**skipped** on Linux/macOS/FreeBSD) | Machine-scoped Chocolatey install via `neotales-ospm-windows` |
| `apt`, `pacman`, `dnf`, `yum`, `apk`, `zypper`, `aur` | `host` | `host` | Linux only (**skipped** on macOS/Windows/FreeBSD) | System package manager via `OspmRegistry` |
| `flatpak` | `user` | `user`, `host` | Linux only (**skipped** on macOS/Windows/FreeBSD) | `--user` or `--system` Flatpak app via `neotales-ospm-linux` |
| `brew` | `user` | `user`, `host` | macOS / Linux (**skipped** on Windows/FreeBSD) | Homebrew formula/cask via `neotales-ospm-unix` |
| `macports` | `host` | `host` | macOS only (**skipped** on Linux/Windows/FreeBSD) | MacPorts (`port`) via `neotales-ospm-unix` |
| `freebsd-ports` | `host` | `host` | FreeBSD only (**skipped** on Linux/macOS/Windows) | FreeBSD Ports (`make` + `pkg`) via `neotales-ospm-unix` |
| `npm`, `pnpm`, `bun`, `deno`, `uv`, `pipx`, `dotnet`, `gem`, `composer`, `cabal`, `jbang`, `luarocks`, `mint`, `mix`, `rv` | `project` | `project`, `user`, `host` | Cross-platform | Language package manager via `OspmRegistry` |
| **`default`** | Matches OS PM | Matches OS PM | Probes host OS manager (`VAELHEARTH_DEFAULT_OSPM` override -> `winget`/`choco`/`scoop` on Windows; `brew`/`macports` on macOS; `freebsd-ports` on FreeBSD; `apt`/`dnf`/`pacman`/`apk`/`zypper`/`yum` on Linux) | Delegates to detected native OS manager |

- **OS Mismatch Skipping:** Declaring an OS-restricted provider (e.g. `choco` in a shared team `vaelenv.ts` run on Linux/macOS) or an `os:` allowlist excluding the host OS records `status: "skipped"` instead of failing.
- **Strict Target Validation (`VH345`):** Explicitly requesting an incompatible target for a provider (e.g. `provider: "choco", target: "project"` or `provider: "brew", target: "project"`) fails fast with **`VH345`**. When `target` is omitted, the provider's natural default is selected automatically.

---

## 2. `github`, `aqua` & Mise-Style Asset Selection

```ts
import { defineConfig } from "vael:hearth";

export default defineConfig({
  tools: [
    "github:BurntSushi/ripgrep",
    {
      id: "aqua:cli/cli",
      version: "v2.50.0",
    },
    {
      id: "kubectl",
      provider: "github",
      repo: "kubernetes/kubectl",
      assetPattern: "kubectl",
      format: "raw",
      target: "project",
    },
    {
      id: "git",
      provider: "choco", // automatically skipped on Linux/macOS!
    },
  ],
});
```

### Verification: TOFU + `vaelenv.lock`
- **`vh tool lock` / unlocked `vh tool install`:** Resolves matching releases/recipes, checks upstream `.sha256` / `checksums*.txt` release assets when present, or computes SHA-256 on the fly (Trust-On-First-Use) and pins exact versions + URLs + digests in `vaelenv.lock`.
- **`vh tool install --locked`:** Refuses missing lock entries (`VH643`) or missing digests (`VH644`) and verifies exact SHA-256 (`VH646` on mismatch without leaving a receipt).

### Windows bare binary names & repairing pre-fix installs

Archive `binaries` entries without an explicit destination (for example `binaries: ["greeter"]`) select the archive member named `greeter` or, on Windows, `greeter.exe`, and install it under the member's actual basename — so a Windows archive member `greeter.exe` installs as `bin/greeter.exe` and the **receipt** records `binaries: ["greeter.exe"]`. The lockfile is different: `vh tool lock` pins the **declared** selector (`greeter`) before install, and `vh tool install --locked` never rewrites it; only certain unlocked installs (where the declaration lacks a sha256 or a url) upsert receipt-derived entries — with their installed basenames — into the lockfile. Do not expect the lockfile to always carry the installed basename. An explicit `src:dest` entry is always exact (including an intentionally extensionless `dest`), and an explicit extension in the destination is never doubled.

Installations made before this behaviour was fixed may contain an extensionless `bin/<name>` file with a receipt recording `binaries: ["<name>"]`; a same-version `vh tool install` reuses that receipt and does **not** repair the name. Repair only the affected tool (from a project declaring it):

```bash
vh tool remove greeter
vh tool install
vh tool verify
vh exec -- greeter
```

Reinstalling once per affected tool/version is enough — other projects referencing the same repaired receipt pick up the corrected basename on their next install. Do not delete the whole data home; removing one tool receipt/version is the supported repair.

### Aqua Recipe Resolution
- Checks `registryPath` (local YAML file or directory tree `pkgs/<owner>/<repo>/registry.yaml`), then `$VAELHEARTH_CACHE_HOME/aqua-registry/<ref>/pkgs/<owner>/<repo>/registry.yaml`, then fetches on demand from `aquaproj/aqua-registry` (overridable via `VAELHEARTH_AQUA_REGISTRY_BASE`).
- Evaluates Aqua `overrides`, `format_overrides`, `version_overrides`, `replacements`, `append_ext`, Go template vars, and `files` (`src` -> `name` mapping).

---

## 3. Zero-PATH-Pollution Activation & Multi-Call Shims

- **Directory-aware shell hook (`vh shell hook <shell> [--shims]`):** Generates prompt/`chpwd` hooks for `bash`, `zsh`, `fish`, `powershell`, and `nushell` calling `vh shell activate <shell> --hook`. Tracks previously injected directories in `__VH_PREV_TOOL_PATHS` so entering a project prepends its active tools and leaving strips them cleanly.
- **Multi-call `vh` shims (`vh tool reshim`, `vh tool exec -- <bin>`):**
  - `vh tool reshim` populates `$VAELHEARTH_DATA_HOME/shims` with symlinks to `vh` (Unix) or tiny `.cmd` shims (Windows).
  - Executing any shim dispatches via `argv[0]` -> resolves the active `vaelenv.*` in the current working directory -> falls back cleanly to `user` receipts and host `PATH` without self-recursion.

### Tool & Runtime CLI Reference

- `vh tool plan | lock | verify | install [id] [--locked] | update [id]`
- `vh tool list | which <binary> | where <id> | remove <id> [--version v]`
- `vh tool use <id> [--provider p] [--target project|user|host] [--version v] [--repo owner/repo] [--asset-pattern pat] [--archive-format fmt] [--url u] [--sha256 h] [--bin b] [--locked]`
- `vh tool reshim | exec -- <binary> [args...]`
- `vh tool pin <id> | unpin <id> | cleanup | purge`
- `vh runtime list | where <name>` (`go`, `node`, `rust`, `python`, `uv`, `deno`, `zig`, `dotnet`, `odin`)

---

## 4. Imperative Package Manager Registry (`vael:ospm` & `vael:tools.ospm`)

All CLI invocations run directly via `neotales_exec::Command` without shell wrapping, honoring the active task's `PATH`.

| Manager | Aliases | Kind | Driver Implementation | Supported Operations |
| --- | --- | --- | --- | --- |
| `apt` | `apt-get` | `os` | `neotales-ospm-linux::apt_cli` (`apt-get`, `apt-cache`, `dpkg-query`, `apt-mark`) | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources`, `pin`, `unpin` |
| `pacman` | — | `os` | `neotales-ospm-linux::pacman_cli` + `pacman` CLI | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `dnf` | `dnf5` | `os` | `neotales-ospm-linux::dnf_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `yum` | — | `os` | `neotales-ospm-linux::yum_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `apk` | — | `os` | Shell-free CLI (`apk`) | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `zypper` | — | `os` | Shell-free CLI (`zypper`) | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `flatpak` | — | `os` | `neotales-ospm-linux::flatpak_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `aur` | — | `os` | `neotales-ospm-linux::aur` (`pacman` `-R`/`-Qm` + AUR RPC) | `remove`, `isInstalled`, `list`, `search` |
| `brew` | `homebrew` | `os` | `neotales-ospm-unix::brew` + `brew` search CLI | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `macports` | `port` | `os` | `neotales-ospm-unix::macports_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `freebsd-ports` | `ports`, `freebsdports` | `os` | `neotales-ospm-unix::freebsd_ports` (`make` + `pkg`) | `install`, `remove`, `isInstalled`, `list`, `search` |
| `choco` | `chocolatey` | `os` | `neotales-ospm-windows::chocolatey_cli` (`--version`/extra CLI fallback) | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `winget` | — | `os` | `neotales-ospm-windows::winget_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search`, `updateSources` |
| `scoop` | — | `os` | `neotales-ospm-windows::scoop_cli` | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `cargo` | — | `lang` | `neotales-ospm-lang-tools::cargo` | `install`, `remove`, `isInstalled`, `list`, `search` |
| `go` | `golang` | `lang` | `neotales-ospm-lang-tools::go` (`@latest` fallback) | `install` |
| `pnpm` | — | `lang` | `neotales-ospm-lang-tools::pnpm` | `install`, `remove`, `isInstalled`, `list`, `search` |
| `bun` | — | `lang` | `neotales-ospm-lang-tools::bun` | `install`, `remove`, `isInstalled`, `list` |
| `npm` | — | `lang` | Shell-free CLI (`npm ... -g`) | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `deno` | — | `lang` | Shell-free CLI (`deno install -g` / `uninstall -g`) | `install`, `remove`, `isInstalled`, `list` |
| `uv` | — | `lang` | `neotales-ospm-lang-tools::uv` | `install`, `remove`, `update`, `isInstalled`, `list` |
| `pipx` | — | `lang` | Shell-free CLI (`pipx`) | `install`, `remove`, `update`, `isInstalled`, `list` |
| `dotnet` | `dotnet-tool` | `lang` | `neotales-ospm-lang-tools::dotnet` | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `gem` | `rubygems` | `lang` | `neotales-ospm-lang-tools::gem` | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `composer` | — | `lang` | `neotales-ospm-lang-tools::composer` | `install`, `remove`, `update`, `isInstalled`, `list`, `search` |
| `cabal` | — | `lang` | `neotales-ospm-lang-tools::cabal` | `install`, `isInstalled`, `list`, `search`, `updateSources` |
| `jbang` | — | `lang` | `neotales-ospm-lang-tools::jbang` | `install`, `remove`, `isInstalled`, `list` |
| `luarocks` | — | `lang` | `neotales-ospm-lang-tools::luarocks` | `install`, `remove`, `isInstalled`, `list`, `search` |
| `mint` | — | `lang` | `neotales-ospm-lang-tools::mint` | `install`, `remove`, `isInstalled`, `list` |
| `mix` | `mix-escript` | `lang` | `neotales-ospm-lang-tools::mix` | `install`, `remove`, `isInstalled`, `list` |
| `rv` | — | `lang` | `neotales-ospm-lang-tools::rv` | `install`, `remove`, `isInstalled`, `list` |

See [`docs/js-api/vael-ospm.md`](js-api/vael-ospm.md) and [`docs/js-api/vael-tools.md`](js-api/vael-tools.md) for JS API types and async examples.
